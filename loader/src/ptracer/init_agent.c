#include <errno.h>
#include <fcntl.h>
#include <inttypes.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#include <sys/mman.h>
#include <sys/ptrace.h>
#include <sys/wait.h>

#include <dlfcn.h>
#include <link.h>

#include "elf_util.h"
#include "init_agent.h"
#include "misc.h"
#include "utils.h"

#ifndef PTRACE_GETSIGMASK
  #define PTRACE_GETSIGMASK 0x420a
#endif

#ifndef PTRACE_SETSIGMASK
  #define PTRACE_SETSIGMASK 0x420b
#endif

#ifndef RTLD_NOW
  #define RTLD_NOW 2
#endif

/* INFO: Ported from NyaZygisk's init lifecycle bridge bootstrap. */

static bool wait_for_init_stop(int *status) {
  while (1) {
    pid_t waited = waitpid(1, status, __WALL);
    if (waited == -1) {
      if (errno == EINTR) continue;

      PLOGE("waitpid init");
      return false;
    }
    if (waited != 1) continue;

    if (!WIFSTOPPED(*status)) {
      char status_str[64];
      parse_status(*status, status_str, sizeof(status_str));
      LOGE("init is not stopped: %s", status_str);
      return false;
    }

    int sig = WSTOPSIG(*status);
    int event = (*status >> 16) & 0xff;

    if (event == PTRACE_EVENT_STOP) return true;

    /* INFO: Forward any pending async signal stop and wait for our interrupt stop. */
    if (event == 0) {
      ptrace(PTRACE_CONT, 1, 0, sig);
    } else {
      ptrace(PTRACE_CONT, 1, 0, 0);
    }
  }
}

static void *find_module_base_by_basename(struct maps_info *map, const char *basename, const char **out_path) {
  for (size_t i = 0; i < map->length; i++) {
    const struct map_entry *m = &map->maps[i];
    if (!m->path || m->offset != 0) continue;

    const char *base = position_after(m->path, '/');
    if (strcmp(base, basename) != 0) continue;

    if (out_path) *out_path = m->path;
    return (void *)m->start;
  }

  return NULL;
}

static void *find_func_addr_by_basename(struct maps_info *local_info, struct maps_info *remote_info, const char *basename, const char *func) {
  const char *local_path = NULL;
  void *local_base = find_module_base_by_basename(local_info, basename, &local_path);
  void *remote_base = find_module_base_by_basename(remote_info, basename, NULL);
  if (!local_base || !remote_base || !local_path) {
    LOGD("failed to find base for %s (local %p remote %p)", basename, local_base, remote_base);
    return NULL;
  }

  ElfImg *img = ElfImg_create(local_path, local_base);
  if (!img) {
    LOGE("failed to open ELF %s", local_path);
    return NULL;
  }

  uint8_t *sym = (uint8_t *)getSymbAddress(img, func);
  if (!sym) {
    LOGW("failed to find symbol %s in %s", func, basename);
    ElfImg_destroy(img);
    return NULL;
  }

  uintptr_t addr = (uintptr_t)sym - (uintptr_t)local_base + (uintptr_t)remote_base;
  ElfImg_destroy(img);

  LOGD("resolved %s!%s at %p", basename, func, (void *)addr);
  return (void *)addr;
}

static uintptr_t push_bytes_on_stack(int pid, struct user_regs_struct *regs, const void *data, size_t len) {
  size_t alloc = (len + 15) & ~(size_t)15;
  if (alloc == 0) alloc = 16;

  regs->REG_SP -= alloc;
  uintptr_t addr = regs->REG_SP;
  if (write_proc(pid, addr, data, len) != (ssize_t)len) {
    LOGE("failed to push %zu bytes on init stack", len);
    return 0;
  }

  return addr;
}

static uintptr_t push_string_on_stack(int pid, struct user_regs_struct *regs, const char *str) {
  return push_bytes_on_stack(pid, regs, str, strlen(str) + 1);
}

static bool find_lib_range(struct maps_info *remote_map, const char *lib_path, uintptr_t *out_start, size_t *out_size) {
  const char *basename = position_after(lib_path, '/');
  dev_t dev = 0;
  ino_t inode = 0;

  for (size_t i = 0; i < remote_map->length; i++) {
    const struct map_entry *m = &remote_map->maps[i];
    if (m->inode == 0 || !m->path) continue;
    if (strstr(m->path, basename) == NULL) continue;

    dev = m->dev;
    inode = m->inode;
    break;
  }

  if (inode == 0) return false;

  uintptr_t min_start = UINTPTR_MAX;
  uintptr_t max_end = 0;
  for (size_t i = 0; i < remote_map->length; i++) {
    const struct map_entry *m = &remote_map->maps[i];
    if (m->dev != dev || m->inode != inode) continue;

    if (m->start < min_start) min_start = m->start;
    if (m->end > max_end) max_end = m->end;
  }

  if (min_start >= max_end) return false;

  *out_start = min_start;
  *out_size = max_end - min_start;
  return true;
}

static bool remote_call_checked(int pid, struct user_regs_struct *regs, uintptr_t func_addr,
                                uintptr_t return_addr, long *args, size_t args_size,
                                uintptr_t *out_ret) {
  uintptr_t ret = remote_call(pid, regs, func_addr, return_addr, args, args_size);
  /* INFO: remote_call returns with REG_IP == return_addr on success; on failure it
           may have stopped somewhere else, so verify the stop address too. */
#if defined(__arm__)
  bool at_return = (((uintptr_t)regs->REG_IP & ~1u) == (return_addr & ~1u));
#else
  bool at_return = ((uintptr_t)regs->REG_IP == return_addr);
#endif
  if (!at_return) {
    LOGE("remote call 0x%" PRIxPTR " did not return to 0x%" PRIxPTR " (at 0x%" PRIxPTR ")",
         func_addr, return_addr, (uintptr_t)regs->REG_IP);
    return false;
  }

  if (out_ret) *out_ret = ret;
  return true;
}

bool inject_init_bridge(const char *lib_path, const char *workdir) {
  if (!lib_path || !workdir) return false;

  LOGI("Installing init lifecycle bridge (lib: %s)", lib_path);

  if (ptrace(PTRACE_SEIZE, 1, 0, 0) == -1) {
    PLOGE("failed to seize init for bridge injection");
    return false;
  }

  if (ptrace(PTRACE_INTERRUPT, 1, 0, 0) == -1) {
    PLOGE("failed to interrupt init for bridge injection");
    ptrace(PTRACE_DETACH, 1, 0, 0);
    return false;
  }

  int status = 0;
  if (!wait_for_init_stop(&status)) {
    ptrace(PTRACE_DETACH, 1, 0, 0);
    return false;
  }

  struct user_regs_struct backup;
  if (!get_regs(1, &backup)) {
    LOGE("failed to get init registers");
    ptrace(PTRACE_DETACH, 1, 0, 0);
    return false;
  }

  struct user_regs_struct regs = backup;
#if defined(__x86_64__)
  regs.orig_rax = -1;
  regs.rax = 0;
#elif defined(__i386__)
  regs.orig_eax = -1;
  regs.eax = 0;
#elif defined(__arm__)
  regs.uregs[17] = -1;
  regs.uregs[0] = 0;
#elif defined(__aarch64__)
  regs.regs[0] = 0;
  regs.pstate &= ~(3ULL << 10);
#endif

  /* INFO: Defer async signals while calling into bionic's dynamic linker. */
  uint64_t old_mask = 0;
  bool mask_saved = false;
  if (ptrace(PTRACE_GETSIGMASK, 1, sizeof(old_mask), &old_mask) == 0) {
    uint64_t new_mask = ~(uint64_t)0;
    const int sync_sigs[] = { SIGSEGV, SIGBUS, SIGILL, SIGFPE, SIGTRAP, SIGABRT, SIGSYS };
    for (size_t i = 0; i < sizeof(sync_sigs) / sizeof(sync_sigs[0]); i++) {
      int sig = sync_sigs[i];
      if (sig > 0 && sig <= 64) new_mask &= ~((uint64_t)1 << (sig - 1));
    }
    if (ptrace(PTRACE_SETSIGMASK, 1, sizeof(new_mask), &new_mask) == 0) mask_saved = true;
  }

  /* INFO: Backup stack scratch region so init's stack is untouched after injection. */
  uintptr_t stack_start = (uintptr_t)(backup.REG_SP - 8192) & ~(uintptr_t)0xf;
  size_t stack_size = (size_t)(backup.REG_SP - stack_start);
  uint8_t *stack_backup = NULL;
  bool stack_saved = false;
  if (stack_size > 0 && stack_size <= 65536) {
    stack_backup = malloc(stack_size);
    if (stack_backup && read_proc(1, stack_start, stack_backup, stack_size) == (ssize_t)stack_size) {
      stack_saved = true;
    } else {
      LOGE("failed to backup init stack");
    }
  }

  bool success = false;
  struct maps_info *local_map = NULL;
  struct maps_info *remote_map = NULL;
  bool dlopened = false;
  uintptr_t remote_handle = 0;
  void *dlopen_addr = NULL;
  void *dlsym_addr = NULL;
  void *dlclose_addr = NULL;
  uintptr_t libc_return_addr = 0;

  local_map = parse_maps("self");
  remote_map = parse_maps("1");
  if (!local_map || !remote_map) {
    LOGE("failed to parse maps for init bridge injection");
    goto cleanup;
  }

  libc_return_addr = (uintptr_t)find_module_return_addr(remote_map, "libc.so");
  if (libc_return_addr == 0) libc_return_addr = 0xdead0000;

  dlopen_addr = find_func_addr_by_basename(local_map, remote_map, "libdl.so", "dlopen");
  dlsym_addr = find_func_addr_by_basename(local_map, remote_map, "libdl.so", "dlsym");
  dlclose_addr = find_func_addr_by_basename(local_map, remote_map, "libdl.so", "dlclose");
  if (!dlopen_addr || !dlsym_addr) {
    LOGE("init lacks libdl/dynamic linker, cannot install bridge");
    goto cleanup;
  }

  uintptr_t remote_path = push_string_on_stack(1, &regs, lib_path);
  if (remote_path == 0) goto cleanup;

  long args[5] = { 0 };
  args[0] = (long)remote_path;
  args[1] = RTLD_NOW;
  uintptr_t ret = 0;
  if (!remote_call_checked(1, &regs, (uintptr_t)dlopen_addr, libc_return_addr, args, 2, &ret)) {
    LOGE("remote dlopen failed");
    goto cleanup;
  }
  if (ret == 0) {
    LOGE("remote dlopen returned null for %s", lib_path);
    goto cleanup;
  }

  remote_handle = ret;
  dlopened = true;
  LOGI("bridge library loaded into init, handle: 0x%" PRIxPTR, remote_handle);

  uintptr_t remote_entry_name = push_string_on_stack(1, &regs, "entry");
  if (remote_entry_name == 0) goto cleanup;

  args[0] = (long)remote_handle;
  args[1] = (long)remote_entry_name;
  if (!remote_call_checked(1, &regs, (uintptr_t)dlsym_addr, libc_return_addr, args, 2, &ret)) {
    LOGE("remote dlsym failed");
    goto cleanup;
  }
  if (ret == 0) {
    LOGE("failed to find 'entry' in bridge library");
    goto cleanup;
  }
  uintptr_t injector_entry = ret;

  free_maps(remote_map);
  remote_map = parse_maps("1");
  if (!remote_map) {
    LOGE("failed to re-parse init maps");
    goto cleanup;
  }

  uintptr_t bridge_start = 0;
  size_t bridge_size = 0;
  if (!find_lib_range(remote_map, lib_path, &bridge_start, &bridge_size)) {
    LOGE("failed to find mapped bridge library range");
    goto cleanup;
  }

  uintptr_t remote_workdir = push_string_on_stack(1, &regs, workdir);
  if (remote_workdir == 0) goto cleanup;

  args[0] = (long)bridge_start;
  args[1] = (long)bridge_size;
  args[2] = (long)remote_workdir;
  args[3] = 1; /* INFO: INIT_AGENT mode */
  if (!remote_call_checked(1, &regs, injector_entry, libc_return_addr, args, 4, &ret)) {
    LOGE("bridge entry did not return cleanly");
    goto cleanup;
  }

  if (ret != 0) {
    LOGI("init lifecycle bridge installed (mapped at 0x%" PRIxPTR ", size %zu)", bridge_start, bridge_size);
    success = true;
  } else {
    LOGW("bridge entry reported failure, rolling back");
  }

cleanup:
  if (!success && dlopened && dlclose_addr) {
    long close_args[1] = { (long)remote_handle };
    (void)remote_call_checked(1, &regs, (uintptr_t)dlclose_addr, libc_return_addr, close_args, 1, NULL);
  }

  if (local_map) free_maps(local_map);
  if (remote_map) free_maps(remote_map);

  /* INFO: Rewrite kernel ERESTART* codes so init never observes leaked errno 512..516. */
  long ret_val = (long)backup.REG_RET;
  if (ret_val == -512 || ret_val == -513 || ret_val == -514 || ret_val == -516) {
    backup.REG_RET = -EINTR;
#if defined(__x86_64__)
    backup.orig_rax = -1;
#elif defined(__i386__)
    backup.orig_eax = -1;
#elif defined(__arm__)
    backup.uregs[17] = -1;
#endif
  }

  if (mask_saved) {
    ptrace(PTRACE_SETSIGMASK, 1, sizeof(old_mask), &old_mask);
  }
  if (stack_saved) {
    write_proc(1, stack_start, stack_backup, stack_size);
  }
  if (stack_backup) free(stack_backup);

  if (!set_regs(1, &backup)) {
    LOGE("failed to restore init registers");
  }

  if (ptrace(PTRACE_DETACH, 1, 0, 0) == -1) {
    PLOGE("failed to detach from init after bridge injection");
  }

  return success;
}
