#include "custom_linker.h"

#include <fcntl.h>
#include <unistd.h>
#include <sys/mman.h>

#include <cstdint>
#include <cstdio>
#include <cstring>
#include <utility>

#include "../custom_linker/cfi.hpp"
#include "../custom_linker/linker.hpp"
#include "logging.h"

namespace {

size_t page_size() {
  long sz = sysconf(_SC_PAGESIZE);
  return sz > 0 ? static_cast<size_t>(sz) : 4096;
}

uintptr_t page_down(uintptr_t addr, size_t pg) {
  return addr & ~(static_cast<uintptr_t>(pg) - 1);
}

uintptr_t page_up(uintptr_t addr, size_t pg) {
  return (addr + pg - 1) & ~(static_cast<uintptr_t>(pg) - 1);
}

/* INFO: Android cross-DSO CFI shadow registration for custom-loaded images. */
void register_cfi_unchecked(uintptr_t base, size_t size) {
  if (base == 0 || size == 0) return;

  FILE *fp = fopen("/proc/self/maps", "re");
  if (fp == nullptr) return;

  uintptr_t shadow_start = 0;
  uintptr_t shadow_end = 0;
  char line[512];
  while (fgets(line, sizeof(line), fp) != nullptr) {
    if (strstr(line, "[anon:cfi shadow]") == nullptr) continue;

    unsigned long start = 0;
    unsigned long end = 0;
    if (sscanf(line, "%lx-%lx", &start, &end) < 2) continue;
    if (shadow_start == 0 || start < shadow_start) shadow_start = start;
    if (end > shadow_end) shadow_end = end;
  }
  fclose(fp);
  if (shadow_start == 0 || shadow_end <= shadow_start) return;

  uintptr_t end = base + size - 1;
  uintptr_t dst = shadow_start + linker::CfiShadowByteOffset(base);
  uintptr_t dst_end = shadow_start + linker::CfiShadowByteOffset(end) + sizeof(uint16_t);
  if (dst < shadow_start || dst_end > shadow_end || dst_end <= dst) {
    LOGE("cfi-shadow: module range outside shadow map");
    return;
  }

  size_t pg = page_size();
  uintptr_t prot_start = page_down(dst, pg);
  uintptr_t prot_end = page_up(dst_end, pg);
  if (mprotect(reinterpret_cast<void *>(prot_start), prot_end - prot_start,
               PROT_READ | PROT_WRITE) != 0) {
    LOGE("cfi-shadow: make writable failed");
    return;
  }

  int changed = linker::CfiMarkUncheckedRange(shadow_start, shadow_end, base, size);

  mprotect(reinterpret_cast<void *>(prot_start), prot_end - prot_start, PROT_READ);

  LOGV("cfi-shadow: marked %d granule(s) unchecked for [%p, %p)", changed,
       reinterpret_cast<void *>(base), reinterpret_cast<void *>(base + size));
}

}  // namespace

extern "C" bool rz_custom_linker_load_file(const char *lib_path, void **out_handle,
                                           bool *out_unsupported) {
  if (out_handle) *out_handle = nullptr;
  if (out_unsupported) *out_unsupported = false;
  if (lib_path == nullptr) return false;

  int fd = open(lib_path, O_RDONLY | O_CLOEXEC);
  if (fd == -1) {
    PLOGE("custom linker: open %s", lib_path);
    return false;
  }

  linker::LoadError err = linker::LoadError::kNone;
  void *handle = linker::Dlopen(fd, lib_path, false, &err);
  close(fd);

  if (handle == nullptr) {
    if (out_unsupported) *out_unsupported = (err == linker::LoadError::kUnsupported);
    if (err == linker::LoadError::kUnsupported) {
      LOGW("custom linker: %s uses unsupported features, falling back: %s", lib_path,
           strerror(ENOTSUP));
    } else {
      LOGE("custom linker: failed to load %s: %s", lib_path, strerror(EINVAL));
    }
    return false;
  }

  if (auto *img = static_cast<linker::Image *>(handle)) {
    register_cfi_unchecked(img->map_start(), img->size());
  }

  if (out_handle) *out_handle = handle;
  return true;
}

extern "C" void *rz_custom_linker_symbol(void *handle, const char *name) {
  if (handle == nullptr || name == nullptr) return nullptr;
  return linker::Dlsym(handle, name);
}

extern "C" bool rz_custom_linker_unload(void *handle) {
  if (handle == nullptr) return true;
  return linker::Dlclose(handle);
}

extern "C" bool rz_custom_linker_is_ours(void *handle) {
  return linker::IsOurHandle(handle);
}
