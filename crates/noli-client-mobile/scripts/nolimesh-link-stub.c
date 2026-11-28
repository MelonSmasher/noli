/*
 * Link-time stand-in for Mesh Core's Android library, used only by
 * build-android.sh and never shipped. Linking libnoli_client_mobile.so
 * against it records `NEEDED libnolimesh.so`, so Android's loader resolves
 * the core symbols from the real libnolimesh.so (Mesh Core's pinned
 * artifact, mobile_c_abi in MOBILE_C_ABI) that the app packages next to it.
 * Signatures follow bindings/c/noli_mesh.h; the bodies never run.
 */
#include <stddef.h>
#include <stdint.h>
#include <stdlib.h>

uint32_t noli_mesh_abi_version(void) { abort(); }
int32_t noli_mesh_wait_ready(uint64_t handle, const char *instance_id, uint32_t timeout_ms, char *err, size_t err_len) { abort(); }
int32_t noli_mesh_dial(uint64_t handle, const char *instance_id, int32_t *out_fd, char *err, size_t err_len) { abort(); }
