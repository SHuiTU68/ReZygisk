#include <dirent.h>
#include <elf.h>
#include <errno.h>
#include <fcntl.h>
#include <inttypes.h>
#include <limits.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

#include <sys/mman.h>
#include <sys/ptrace.h>
#include <sys/stat.h>
#include <sys/uio.h>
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

#ifndef NT_PRFPREG
  #define NT_PRFPREG 2
#endif

#ifndef NT_ARM_SYSTEM_CALL
  #define NT_ARM_SYSTEM_CALL 0x404
#endif

#ifndef NT_ARM_VFP
  #define NT_ARM_VFP 0x400
#endif

#ifndef PTRACE_SET_SYSCALL
  #define PTRACE_SET_SYSCALL 23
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
    if (event == 0 && sig != SIGSTOP && sig != SIGTRAP) {
      ptrace(PTRACE_CONT, 1, 0, sig);
    } else {
      ptrace(PTRACE_CONT, 1, 0, 0);
    }
  }
}

#if defined(__LP64__)
  #define ELF_ST_TYPE_OF(sym) ELF64_ST_TYPE((sym).st_info)
#else
  #define ELF_ST_TYPE_OF(sym) ELF32_ST_TYPE((sym).st_info)
#endif

struct fp_regs_backup {
  int pid;
  unsigned long regset;
  uint8_t buf[1024] __attribute__((aligned(16)));
  size_t len;
  bool active;
};

static void save_fp_regs(struct fp_regs_backup *backup, int pid) {
  memset(backup, 0, sizeof(*backup));
  backup->pid = pid;

  const unsigned long candidates[] = {
    #if defined(__arm__)
      NT_ARM_VFP,
    #endif
    NT_PRFPREG
  };
  for (size_t i = 0; i < sizeof(candidates) / sizeof(candidates[0]); i++) {
    struct iovec iov = { .iov_base = backup->buf, .iov_len = sizeof(backup->buf) };
    if (ptrace(PTRACE_GETREGSET, pid, (void *)candidates[i], &iov) == 0 &&
        iov.iov_len > 0 && iov.iov_len <= sizeof(backup->buf)) {
      backup->regset = candidates[i];
      backup->len = iov.iov_len;
      backup->active = true;
      return;
    }
  }

  LOGW("FP/SIMD state unavailable for pid %d, continuing best-effort", pid);
}

static void restore_fp_regs(struct fp_regs_backup *backup) {
  if (!backup->active) return;

  struct iovec iov = { .iov_base = backup->buf, .iov_len = backup->len };
  if (ptrace(PTRACE_SETREGSET, backup->pid, (void *)backup->regset, &iov) == -1) {
    LOGW("FP/SIMD restore failed for pid %d: %s", backup->pid, strerror(errno));
  }
}

static void cancel_syscall_restart(int pid) {
  #if defined(__arm__)
    if (ptrace(PTRACE_SET_SYSCALL, pid, 0, (void *)(intptr_t)-1) != 0) {
      LOGW("PTRACE_SET_SYSCALL(-1) failed for pid %d: %s", pid, strerror(errno));
    }
  #elif defined(__aarch64__)
    int sysno = -1;
    struct iovec iov = { .iov_base = &sysno, .iov_len = sizeof(sysno) };
    if (ptrace(PTRACE_SETREGSET, pid, (void *)NT_ARM_SYSTEM_CALL, &iov) != 0) {
      LOGW("PTRACE_SETREGSET(NT_ARM_SYSTEM_CALL, -1) failed for pid %d: %s", pid, strerror(errno));
    }
  #else
    (void)pid;
  #endif
}

static const struct map_entry *find_module_map_by_basename(const struct maps_info *map, const char *basename) {
  for (size_t i = 0; i < map->length; i++) {
    const struct map_entry *m = &map->maps[i];
    if (!m->path || m->offset != 0) continue;

    const char *base = position_after(m->path, '/');
    size_t base_len = strlen(base);
    const char deleted_suffix[] = " (deleted)";
    if (base_len > sizeof(deleted_suffix) - 1 &&
        strcmp(base + base_len - (sizeof(deleted_suffix) - 1), deleted_suffix) == 0) {
      base_len -= sizeof(deleted_suffix) - 1;
    }

    if (strlen(basename) == base_len && strncmp(base, basename, base_len) == 0) return m;
  }

  return NULL;
}

static uint8_t *load_remote_module_elf(int pid, const struct map_entry *map, size_t *out_size) {
  if (!map || !map->path || map->path[0] != '/') return NULL;

  char proc_path[PATH_MAX];
  int n = snprintf(proc_path, sizeof(proc_path), "/proc/%d/root%s", pid, map->path);
  const char *candidates[2] = { NULL, map->path };
  if (n > 0 && (size_t)n < sizeof(proc_path)) candidates[0] = proc_path;

  for (size_t i = 0; i < sizeof(candidates) / sizeof(candidates[0]); i++) {
    if (!candidates[i]) continue;

    int fd = open(candidates[i], O_RDONLY | O_CLOEXEC);
    if (fd < 0) continue;

    struct stat st;
    if (fstat(fd, &st) != 0 || !S_ISREG(st.st_mode) || st.st_size <= (off_t)sizeof(ElfW(Ehdr)) ||
        st.st_size > (off_t)(64U << 20) || (map->inode != 0 && st.st_ino != map->inode)) {
      close(fd);
      continue;
    }

    size_t size = (size_t)st.st_size;
    void *data = mmap(NULL, size, PROT_READ, MAP_PRIVATE, fd, 0);
    close(fd);
    if (data == MAP_FAILED) continue;

    *out_size = size;
    return (uint8_t *)data;
  }

  return NULL;
}

static bool match_elf_symbol(const ElfW(Sym) *sym, const char *strtab, size_t strsz,
                             const char *func, uintptr_t map0_vaddr, uintptr_t *out_offset) {
  if (sym->st_shndx == SHN_UNDEF || sym->st_value == 0) return false;

  unsigned char st_type = ELF_ST_TYPE_OF(*sym);
  /* INFO: Reject STT_GNU_IFUNC (10): st_value is the resolver entrypoint. */
  if (st_type == 10 || (st_type != STT_FUNC && st_type != STT_NOTYPE)) return false;
  if (sym->st_name >= strsz) return false;

  const char *name_ptr = strtab + sym->st_name;
  const size_t max_rem = strsz - sym->st_name;
  if (max_rem <= strlen(func)) return false;
  if (memcmp(name_ptr, func, strlen(func)) != 0 || name_ptr[strlen(func)] != '\0') return false;

  *out_offset = (uintptr_t)sym->st_value - map0_vaddr;
  return true;
}

static size_t compute_gnu_hash_sym_count(const uint32_t *hash, size_t avail_bytes) {
  if (!hash || avail_bytes < 16) return 0;

  const size_t buckets = hash[0];
  const size_t symndx = hash[1];
  const size_t bloom = hash[2];
  if (!buckets || !bloom || bloom > (avail_bytes - 16) / sizeof(ElfW(Addr))) return 0;

  const size_t after_bloom = 16 + bloom * sizeof(ElfW(Addr));
  if (buckets > (avail_bytes - after_bloom) / sizeof(uint32_t)) return 0;

  const size_t after_buckets = after_bloom + buckets * sizeof(uint32_t);
  const uint32_t *bucket_arr = (const uint32_t *)((const uint8_t *)hash + after_bloom);
  const uint32_t *chain_arr = (const uint32_t *)((const uint8_t *)hash + after_buckets);
  const size_t max_chains = (avail_bytes - after_buckets) / sizeof(uint32_t);

  size_t max_count = symndx;
  for (size_t i = 0; i < buckets; i++) {
    const size_t first = bucket_arr[i];
    if (!first) continue;
    if (first < symndx || first - symndx >= max_chains) return 0;

    size_t idx = first - symndx;
    do {
      if (idx >= max_chains) return 0;
    } while ((chain_arr[idx++] & 1U) == 0);

    if (symndx + idx > max_count) max_count = symndx + idx;
  }

  return max_count;
}

static const uint8_t *elf_vaddr_to_file_ptr(const uint8_t *base, size_t size, const ElfW(Phdr) *phdrs,
                                            ElfW(Half) phnum, uintptr_t vaddr, size_t *avail_out) {
  for (ElfW(Half) i = 0; i < phnum; i++) {
    const ElfW(Phdr) *ph = &phdrs[i];
    if (ph->p_type != PT_LOAD) continue;
    if (vaddr >= (uintptr_t)ph->p_vaddr && (vaddr - (uintptr_t)ph->p_vaddr) < ph->p_filesz) {
      const uintptr_t delta = vaddr - (uintptr_t)ph->p_vaddr;
      const uintptr_t file_off = (uintptr_t)ph->p_offset + delta;
      if (file_off < size) {
        const size_t seg_rem = (size_t)(ph->p_filesz - delta);
        const size_t file_rem = size - (size_t)file_off;
        *avail_out = seg_rem < file_rem ? seg_rem : file_rem;
        return base + file_off;
      }
    }
  }

  *avail_out = 0;
  return NULL;
}

static bool resolve_symbol_in_elf_bytes(const uint8_t *base, size_t size, const char *func, uintptr_t *out_offset) {
  if (!base || size < sizeof(ElfW(Ehdr))) return false;

  const ElfW(Ehdr) *ehdr = (const ElfW(Ehdr) *)base;
  const unsigned char expected_class = (sizeof(void *) == 8) ? ELFCLASS64 : ELFCLASS32;
  if (memcmp(ehdr->e_ident, ELFMAG, SELFMAG) != 0 ||
      ehdr->e_ident[EI_CLASS] != expected_class ||
      ehdr->e_ident[EI_DATA] != ELFDATA2LSB ||
      ehdr->e_phentsize != sizeof(ElfW(Phdr)) || ehdr->e_phnum == 0 ||
      ehdr->e_phoff > size ||
      (size_t)ehdr->e_phnum * sizeof(ElfW(Phdr)) > size - ehdr->e_phoff) {
    return false;
  }

  const ElfW(Phdr) *phdrs = (const ElfW(Phdr) *)(base + ehdr->e_phoff);
  bool found_load = false;
  uintptr_t map0_vaddr = 0;
  const ElfW(Phdr) *dyn_phdr = NULL;
  for (ElfW(Half) i = 0; i < ehdr->e_phnum; i++) {
    if (phdrs[i].p_type == PT_LOAD) {
      if (phdrs[i].p_offset == 0) {
        map0_vaddr = (uintptr_t)phdrs[i].p_vaddr;
        found_load = true;
      } else if (!found_load) {
        map0_vaddr = (uintptr_t)(phdrs[i].p_vaddr - phdrs[i].p_offset);
        found_load = true;
      }
    } else if (phdrs[i].p_type == PT_DYNAMIC) {
      dyn_phdr = &phdrs[i];
    }
  }
  if (!found_load) return false;

  if (ehdr->e_shoff != 0 && ehdr->e_shnum > 0 && ehdr->e_shentsize == sizeof(ElfW(Shdr)) &&
      ehdr->e_shoff <= size &&
      (size_t)ehdr->e_shnum * sizeof(ElfW(Shdr)) <= size - ehdr->e_shoff) {
    const ElfW(Shdr) *shdrs = (const ElfW(Shdr) *)(base + ehdr->e_shoff);
    const ElfW(Word) target_types[2] = { SHT_DYNSYM, SHT_SYMTAB };
    for (size_t t = 0; t < 2; t++) {
      for (ElfW(Half) i = 0; i < ehdr->e_shnum; i++) {
        if (shdrs[i].sh_type != target_types[t]) continue;
        if (shdrs[i].sh_link >= ehdr->e_shnum || shdrs[i].sh_entsize != sizeof(ElfW(Sym))) continue;

        const ElfW(Shdr) *strtab_sh = &shdrs[shdrs[i].sh_link];
        if (shdrs[i].sh_offset > size || shdrs[i].sh_size > size - shdrs[i].sh_offset ||
            strtab_sh->sh_offset > size || strtab_sh->sh_size > size - strtab_sh->sh_offset) {
          continue;
        }

        const ElfW(Sym) *symbols = (const ElfW(Sym) *)(base + shdrs[i].sh_offset);
        const char *strings = (const char *)(base + strtab_sh->sh_offset);
        const size_t count = shdrs[i].sh_size / sizeof(ElfW(Sym));
        for (size_t j = 1; j < count; j++) {
          if (match_elf_symbol(&symbols[j], strings, strtab_sh->sh_size, func, map0_vaddr, out_offset)) return true;
        }
      }
    }
  }

  if (dyn_phdr && dyn_phdr->p_offset <= size && dyn_phdr->p_filesz <= size - dyn_phdr->p_offset) {
    const ElfW(Dyn) *dyn = (const ElfW(Dyn) *)(base + dyn_phdr->p_offset);
    const size_t dyn_count = dyn_phdr->p_filesz / sizeof(ElfW(Dyn));
    uintptr_t symtab_vaddr = 0;
    uintptr_t strtab_vaddr = 0;
    uintptr_t hash_vaddr = 0;
    uintptr_t gnu_hash_vaddr = 0;
    size_t strsz = 0;
    size_t syment = sizeof(ElfW(Sym));

    for (size_t i = 0; i < dyn_count; i++) {
      if (dyn[i].d_tag == DT_NULL) break;
      switch (dyn[i].d_tag) {
        case DT_SYMTAB: symtab_vaddr = (uintptr_t)dyn[i].d_un.d_ptr; break;
        case DT_STRTAB: strtab_vaddr = (uintptr_t)dyn[i].d_un.d_ptr; break;
        case DT_STRSZ: strsz = (size_t)dyn[i].d_un.d_val; break;
        case DT_SYMENT: syment = (size_t)dyn[i].d_un.d_val; break;
        case DT_HASH: hash_vaddr = (uintptr_t)dyn[i].d_un.d_ptr; break;
        case DT_GNU_HASH: gnu_hash_vaddr = (uintptr_t)dyn[i].d_un.d_ptr; break;
        default: break;
      }
    }

    if (symtab_vaddr && strtab_vaddr && syment == sizeof(ElfW(Sym))) {
      size_t sym_avail = 0;
      size_t str_avail = 0;
      const ElfW(Sym) *symbols = (const ElfW(Sym) *)elf_vaddr_to_file_ptr(base, size, phdrs, ehdr->e_phnum, symtab_vaddr, &sym_avail);
      const char *strings = (const char *)elf_vaddr_to_file_ptr(base, size, phdrs, ehdr->e_phnum, strtab_vaddr, &str_avail);
      if (symbols && strings) {
        const size_t eff_strsz = strsz ? (strsz < str_avail ? strsz : str_avail) : str_avail;
        size_t sym_count = 0;
        if (hash_vaddr) {
          size_t hash_avail = 0;
          const uint32_t *h = (const uint32_t *)elf_vaddr_to_file_ptr(base, size, phdrs, ehdr->e_phnum, hash_vaddr, &hash_avail);
          if (h && hash_avail >= 8) sym_count = h[1];
        }
        if (!sym_count && gnu_hash_vaddr) {
          size_t gh_avail = 0;
          const uint32_t *gh = (const uint32_t *)elf_vaddr_to_file_ptr(base, size, phdrs, ehdr->e_phnum, gnu_hash_vaddr, &gh_avail);
          sym_count = compute_gnu_hash_sym_count(gh, gh_avail);
        }

        const size_t max_syms = sym_avail / sizeof(ElfW(Sym));
        if (sym_count > max_syms) sym_count = max_syms;
        for (size_t j = 1; j < sym_count; j++) {
          if (match_elf_symbol(&symbols[j], strings, eff_strsz, func, map0_vaddr, out_offset)) return true;
        }
      }
    }
  }

  return false;
}

static bool resolve_symbol_in_remote_memory(int pid, const struct map_entry *map,
                                             const char *func, uintptr_t *out_offset) {
  if (!map || map->start == 0) return false;

  ElfW(Ehdr) ehdr;
  if (read_proc(pid, map->start, &ehdr, sizeof(ehdr)) != (ssize_t)sizeof(ehdr)) return false;

  const unsigned char expected_class = (sizeof(void *) == 8) ? ELFCLASS64 : ELFCLASS32;
  if (memcmp(ehdr.e_ident, ELFMAG, SELFMAG) != 0 ||
      ehdr.e_ident[EI_CLASS] != expected_class ||
      ehdr.e_ident[EI_DATA] != ELFDATA2LSB ||
      ehdr.e_phentsize != sizeof(ElfW(Phdr)) || ehdr.e_phnum == 0 || ehdr.e_phnum > 64) {
    return false;
  }

  ElfW(Phdr) *phdrs = malloc((size_t)ehdr.e_phnum * sizeof(ElfW(Phdr)));
  if (!phdrs) return false;
  if (read_proc(pid, map->start + ehdr.e_phoff, phdrs,
                (size_t)ehdr.e_phnum * sizeof(ElfW(Phdr))) !=
      (ssize_t)((size_t)ehdr.e_phnum * sizeof(ElfW(Phdr)))) {
    free(phdrs);
    return false;
  }

  bool found_load = false;
  uintptr_t map0_vaddr = 0;
  const ElfW(Phdr) *dyn_ph = NULL;
  for (ElfW(Half) i = 0; i < ehdr.e_phnum; i++) {
    if (phdrs[i].p_type == PT_LOAD) {
      if (phdrs[i].p_offset == 0) {
        map0_vaddr = (uintptr_t)phdrs[i].p_vaddr;
        found_load = true;
      } else if (!found_load) {
        map0_vaddr = (uintptr_t)(phdrs[i].p_vaddr - phdrs[i].p_offset);
        found_load = true;
      }
    } else if (phdrs[i].p_type == PT_DYNAMIC && phdrs[i].p_memsz >= sizeof(ElfW(Dyn)) &&
               phdrs[i].p_memsz <= 65536) {
      dyn_ph = &phdrs[i];
    }
  }
  if (!found_load || !dyn_ph) {
    free(phdrs);
    return false;
  }

  const uintptr_t runtime_bias = map->start - map0_vaddr;
  size_t dyn_count = (size_t)dyn_ph->p_memsz / sizeof(ElfW(Dyn));
  ElfW(Dyn) *dyns = malloc(dyn_count * sizeof(ElfW(Dyn)));
  if (!dyns) {
    free(phdrs);
    return false;
  }
  if (read_proc(pid, runtime_bias + dyn_ph->p_vaddr, dyns, dyn_count * sizeof(ElfW(Dyn))) !=
      (ssize_t)(dyn_count * sizeof(ElfW(Dyn)))) {
    free(dyns);
    free(phdrs);
    return false;
  }

  uintptr_t symtab_vaddr = 0;
  uintptr_t strtab_vaddr = 0;
  uintptr_t hash_vaddr = 0;
  uintptr_t gnu_hash_vaddr = 0;
  size_t strsz = 0;
  size_t syment = sizeof(ElfW(Sym));
  for (size_t i = 0; i < dyn_count; i++) {
    if (dyns[i].d_tag == DT_NULL) break;
    switch (dyns[i].d_tag) {
      case DT_SYMTAB: symtab_vaddr = (uintptr_t)dyns[i].d_un.d_ptr; break;
      case DT_STRTAB: strtab_vaddr = (uintptr_t)dyns[i].d_un.d_ptr; break;
      case DT_STRSZ: strsz = (size_t)dyns[i].d_un.d_val; break;
      case DT_SYMENT: syment = (size_t)dyns[i].d_un.d_val; break;
      case DT_HASH: hash_vaddr = (uintptr_t)dyns[i].d_un.d_ptr; break;
      case DT_GNU_HASH: gnu_hash_vaddr = (uintptr_t)dyns[i].d_un.d_ptr; break;
      default: break;
    }
  }
  free(dyns);

  if (!symtab_vaddr || !strtab_vaddr || !strsz || strsz > (4U << 20) ||
      syment != sizeof(ElfW(Sym))) {
    free(phdrs);
    return false;
  }

  /* INFO: Dynamic pointers in a PIE/DSO are virtual addresses. Translate them to
           runtime addresses inside the target mapping. */
  #define TO_RT(ptr) (runtime_bias + (uintptr_t)(ptr))
  const uintptr_t symtab_rt = TO_RT(symtab_vaddr);
  const uintptr_t strtab_rt = TO_RT(strtab_vaddr);
  const uintptr_t hash_rt = hash_vaddr ? TO_RT(hash_vaddr) : 0;
  const uintptr_t gnu_hash_rt = gnu_hash_vaddr ? TO_RT(gnu_hash_vaddr) : 0;

  size_t sym_count = 0;
  if (hash_rt) {
    uint32_t hdr[2] = { 0 };
    if (read_proc(pid, hash_rt, hdr, sizeof(hdr)) == (ssize_t)sizeof(hdr)) sym_count = hdr[1];
  }
  if (!sym_count && gnu_hash_rt) {
    for (ElfW(Half) i = 0; i < ehdr.e_phnum; i++) {
      if (phdrs[i].p_type != PT_LOAD) continue;
      uintptr_t seg_start = runtime_bias + (uintptr_t)phdrs[i].p_vaddr;
      uintptr_t seg_end = seg_start + (uintptr_t)phdrs[i].p_filesz;
      if (gnu_hash_rt < seg_start || gnu_hash_rt >= seg_end) continue;
      size_t gh_len = (size_t)(seg_end - gnu_hash_rt);
      if (gh_len > (256U << 10)) gh_len = 256U << 10;
      uint8_t *gh_buf = malloc(gh_len);
      if (gh_buf) {
        if (read_proc(pid, gnu_hash_rt, gh_buf, gh_len) == (ssize_t)gh_len) {
          sym_count = compute_gnu_hash_sym_count((const uint32_t *)gh_buf, gh_len);
        }
        free(gh_buf);
      }
      break;
    }
  }
  free(phdrs);
  if (!sym_count || sym_count > 131072) return false;

  char *strtab = malloc(strsz);
  ElfW(Sym) *syms = malloc(sym_count * sizeof(ElfW(Sym)));
  if (!strtab || !syms) {
    free(strtab);
    free(syms);
    return false;
  }

  bool ok = false;
  if (read_proc(pid, strtab_rt, strtab, strsz) == (ssize_t)strsz &&
      read_proc(pid, symtab_rt, syms, sym_count * sizeof(ElfW(Sym))) ==
        (ssize_t)(sym_count * sizeof(ElfW(Sym)))) {
    for (size_t j = 1; j < sym_count; j++) {
      if (match_elf_symbol(&syms[j], strtab, strsz, func, map0_vaddr, out_offset)) {
        ok = true;
        break;
      }
    }
  }

  free(strtab);
  free(syms);
  #undef TO_RT
  return ok;
}

static void *resolve_remote_module_symbol(int pid, struct maps_info *remote_map, const char *basename, const char *func) {
  const struct map_entry *map = find_module_map_by_basename(remote_map, basename);
  if (!map) return NULL;

  uintptr_t offset = 0;
  bool ok = false;

  size_t size = 0;
  uint8_t *data = load_remote_module_elf(pid, map, &size);
  if (data) {
    ok = resolve_symbol_in_elf_bytes(data, size, func, &offset);
    munmap(data, size);
    if (!ok) LOGW("failed to resolve %s!%s from ELF file, trying process memory", basename, func);
  } else {
    LOGW("failed to read ELF %s from pid %d, trying process memory", basename, pid);
  }

  if (!ok) {
    ok = resolve_symbol_in_remote_memory(pid, map, func, &offset);
  }
  if (!ok) {
    LOGW("failed to resolve %s!%s from process memory", basename, func);
    return NULL;
  }

  void *addr = (void *)(map->start + offset);
  LOGD("resolved remote %s!%s at %p", basename, func, addr);
  return addr;
}

static void *resolve_libdl_symbol(int pid, struct maps_info *remote_map, const char *func) {
  void *addr = resolve_remote_module_symbol(pid, remote_map, "libdl.so", func);
  if (addr) return addr;

  const char *linker_symbol = NULL;
  if (strcmp(func, "dlopen") == 0) linker_symbol = "__dl_dlopen";
  else if (strcmp(func, "dlsym") == 0) linker_symbol = "__dl_dlsym";
  else if (strcmp(func, "dlclose") == 0) linker_symbol = "__dl_dlclose";
  else if (strcmp(func, "dlerror") == 0) linker_symbol = "__dl_dlerror";
  if (linker_symbol) {
    addr = resolve_remote_module_symbol(pid, remote_map, LP_SELECT("linker", "linker64"), linker_symbol);
  }

  return addr;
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

struct quiesce_state {
  pid_t *tids;
  size_t count;
  size_t capacity;
};

static int wait_thread_interrupt_stop(pid_t tid, long timeout_ms) {
  struct timespec started;
  clock_gettime(CLOCK_MONOTONIC, &started);
  long sleep_ms = 1;

  for (;;) {
    int status = 0;
    pid_t waited = waitpid(tid, &status, __WALL | WNOHANG);
    if (waited == -1) {
      if (errno == EINTR) continue;
      return 0;
    }

    if (waited == tid) {
      if (WIFEXITED(status) || WIFSIGNALED(status)) return 0;
      if (WIFSTOPPED(status)) {
        if ((status >> 16) == PTRACE_EVENT_STOP || WSTOPSIG(status) == SIGSTOP) return 1;

        int sig = (status >> 16) == 0 ? WSTOPSIG(status) : 0;
        if (sig == SIGSTOP || sig == SIGTRAP) sig = 0;
        if (ptrace(PTRACE_CONT, tid, 0, sig) == -1) return 0;
      }
    }

    struct timespec now;
    clock_gettime(CLOCK_MONOTONIC, &now);
    long elapsed_ms = (now.tv_sec - started.tv_sec) * 1000L +
                      (now.tv_nsec - started.tv_nsec) / 1000000L;
    if (elapsed_ms >= timeout_ms) return -1;

    struct timespec ts = { .tv_sec = 0, .tv_nsec = sleep_ms * 1000000L };
    nanosleep(&ts, NULL);
    if (sleep_ms < 5) sleep_ms++;
  }
}

static void unquiesce_threads(struct quiesce_state *q) {
  for (size_t i = 0; i < q->count; i++) ptrace(PTRACE_DETACH, q->tids[i], 0, 0);

  free(q->tids);
  q->tids = NULL;
  q->count = 0;
  q->capacity = 0;
}

static bool quiesce_init_threads(struct quiesce_state *q) {
  memset(q, 0, sizeof(*q));

  DIR *dir = opendir("/proc/1/task");
  if (!dir) {
    PLOGE("opendir /proc/1/task");
    return false;
  }

  struct timespec started;
  clock_gettime(CLOCK_MONOTONIC, &started);
  bool ok = true;
  struct dirent *de;

  while ((de = readdir(dir)) != NULL) {
    if (de->d_name[0] < '0' || de->d_name[0] > '9') continue;

    char *end = NULL;
    long value = strtol(de->d_name, &end, 10);
    if (!end || *end != '\0' || value <= 1) continue;

    struct timespec now;
    clock_gettime(CLOCK_MONOTONIC, &now);
    long elapsed_ms = (now.tv_sec - started.tv_sec) * 1000L +
                      (now.tv_nsec - started.tv_nsec) / 1000000L;
    if (elapsed_ms >= 500) {
      LOGW("thread quiesce budget exhausted");
      ok = false;
      break;
    }

    pid_t tid = (pid_t)value;
    if (ptrace(PTRACE_SEIZE, tid, 0, 0) == -1) continue;
    if (ptrace(PTRACE_INTERRUPT, tid, 0, 0) == -1) {
      ptrace(PTRACE_DETACH, tid, 0, 0);
      continue;
    }

    int stopped = wait_thread_interrupt_stop(tid, 150);
    if (stopped != 1) {
      ptrace(PTRACE_DETACH, tid, 0, 0);
      if (stopped == -1) {
        LOGW("tid %d did not quiesce in time", tid);
        ok = false;
        break;
      }
      continue;
    }

    if (q->count == q->capacity) {
      size_t new_capacity = q->capacity ? q->capacity * 2 : 8;
      pid_t *new_tids = (pid_t *)realloc(q->tids, new_capacity * sizeof(pid_t));
      if (!new_tids) {
        ok = false;
        ptrace(PTRACE_DETACH, tid, 0, 0);
        break;
      }
      q->tids = new_tids;
      q->capacity = new_capacity;
    }
    q->tids[q->count++] = tid;
  }

  closedir(dir);
  if (!ok) unquiesce_threads(q);
  return ok;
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

  struct fp_regs_backup fp_backup;
  save_fp_regs(&fp_backup, 1);

  /* INFO: Cancel any in-progress syscall restart state before executing remote calls. */
  cancel_syscall_restart(1);

  struct user_regs_struct regs = backup;
  /* INFO: Reserve scratch slack below the interrupted frame before pushing arguments. */
  regs.REG_SP = (regs.REG_SP - 256) & ~(uintptr_t)0xf;
#if defined(__x86_64__)
  regs.orig_rax = -1;
  regs.rax = 0;
#elif defined(__i386__)
  regs.orig_eax = -1;
  regs.eax = 0;
#elif defined(__arm__)
  regs.uregs[0] = 0;
  regs.uregs[16] &= ~0x0600fc00lu;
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
  bool keep_mapped = false;
  struct maps_info *remote_map = NULL;
  bool dlopened = false;
  uintptr_t remote_handle = 0;
  void *dlopen_addr = NULL;
  void *dlsym_addr = NULL;
  void *dlclose_addr = NULL;
  void *dlerror_addr = NULL;
  uintptr_t libc_return_addr = 0;

  remote_map = parse_maps("1");
  if (!remote_map) {
    LOGE("failed to parse maps for init bridge injection");
    goto cleanup;
  }

  libc_return_addr = (uintptr_t)find_module_return_addr(remote_map, "libc.so");
  if (libc_return_addr == 0) libc_return_addr = 0xdead0000;

  dlopen_addr = resolve_libdl_symbol(1, remote_map, "dlopen");
  dlsym_addr = resolve_libdl_symbol(1, remote_map, "dlsym");
  dlclose_addr = resolve_libdl_symbol(1, remote_map, "dlclose");
  dlerror_addr = resolve_libdl_symbol(1, remote_map, "dlerror");
  if (!dlopen_addr || !dlsym_addr) {
    LOGE("init lacks libdl/linker dlopen/dlsym, cannot install bridge");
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
    if (dlerror_addr) {
      uintptr_t err_ptr = 0;
      if (remote_call_checked(1, &regs, (uintptr_t)dlerror_addr, libc_return_addr, NULL, 0, &err_ptr) && err_ptr) {
        char err_buf[257] = { 0 };
        if (read_proc(1, err_ptr, err_buf, sizeof(err_buf) - 1) > 0) LOGE("dlopen error: %s", err_buf);
      }
    }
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

  struct quiesce_state quiesce;
  if (!quiesce_init_threads(&quiesce)) {
    LOGE("failed to quiesce init threads before installing bridge");
    goto cleanup;
  }

  bool entry_returned = remote_call_checked(1, &regs, injector_entry, libc_return_addr, args, 4, &ret);
  unquiesce_threads(&quiesce);

  if (!entry_returned) {
    LOGE("bridge entry did not return cleanly");
    goto cleanup;
  }

  if (ret == 1) {
    LOGI("init lifecycle bridge installed (mapped at 0x%" PRIxPTR ", size %zu)", bridge_start, bridge_size);
    success = true;
  } else if (ret == 2) {
    LOGE("bridge entry reported rollback failure; keeping library mapped");
    keep_mapped = true;
  } else {
    LOGW("bridge entry reported failure, rolling back");
  }

cleanup:
  if (!success && dlopened && dlclose_addr && !keep_mapped) {
    long close_args[1] = { (long)remote_handle };
    (void)remote_call_checked(1, &regs, (uintptr_t)dlclose_addr, libc_return_addr, close_args, 1, NULL);
  }

  if (remote_map) free_maps(remote_map);

  /* INFO: Rewrite kernel ERESTART* codes so init never observes leaked errno 512..516. */
  long ret_val = (long)backup.REG_RET;
  if (ret_val == -512 || ret_val == -513 || ret_val == -514 || ret_val == -516) {
    backup.REG_RET = -EINTR;
#if defined(__x86_64__)
    backup.orig_rax = -1;
#elif defined(__i386__)
    backup.orig_eax = -1;
#elif defined(__arm__) || defined(__aarch64__)
    cancel_syscall_restart(1);
#endif
  }

  if (mask_saved) {
    ptrace(PTRACE_SETSIGMASK, 1, sizeof(old_mask), &old_mask);
  }
  if (stack_saved) {
    write_proc(1, stack_start, stack_backup, stack_size);
  }
  if (stack_backup) free(stack_backup);
  restore_fp_regs(&fp_backup);

  if (!set_regs(1, &backup)) {
    LOGE("failed to restore init registers");
  }

  if (ptrace(PTRACE_DETACH, 1, 0, 0) == -1) {
    PLOGE("failed to detach from init after bridge injection");
  }

  return success;
}
