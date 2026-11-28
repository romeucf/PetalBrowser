/* The upstream Rust SDK references these symbols even without WASI.
 * The Petal API never supplies a WASI context or accepts guest imports.
 */
#include "wasm_export.h"

void wasm_runtime_set_wasi_args(wasm_module_t module, const char *dirs[],
                                uint32_t dir_count, const char *mapped_dirs[],
                                uint32_t mapped_dir_count, const char *env[],
                                uint32_t env_count, char *argv[], int argc)
{
    (void)module;
    (void)dirs;
    (void)dir_count;
    (void)mapped_dirs;
    (void)mapped_dir_count;
    (void)env;
    (void)env_count;
    (void)argv;
    (void)argc;
}

void wasm_runtime_set_wasi_addr_pool(wasm_module_t module, const char *addresses[],
                                     uint32_t count)
{
    (void)module;
    (void)addresses;
    (void)count;
}

void wasm_runtime_set_wasi_ns_lookup_pool(wasm_module_t module, const char *hosts[],
                                          uint32_t count)
{
    (void)module;
    (void)hosts;
    (void)count;
}

uint32_t wasm_runtime_get_wasi_exit_code(wasm_module_inst_t instance)
{
    (void)instance;
    return UINT32_MAX;
}
