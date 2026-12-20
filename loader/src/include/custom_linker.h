#ifndef CUSTOM_LINKER_H
#define CUSTOM_LINKER_H

#include <stdbool.h>

#ifdef __cplusplus
extern "C" {
#endif

bool rz_custom_linker_load_file(const char *lib_path, void **out_handle, bool *out_unsupported);
void *rz_custom_linker_symbol(void *handle, const char *name);
bool rz_custom_linker_unload(void *handle);
bool rz_custom_linker_is_ours(void *handle);

#ifdef __cplusplus
}
#endif

#endif /* CUSTOM_LINKER_H */
