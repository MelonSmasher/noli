/*
 * The three Mesh Core symbols noli-client-mobile calls, for the Swift and
 * Kotlin binding hosts (tests/hosts/run.sh). Instead of a mesh tunnel, each
 * dial connects to a real noli-server's paired-application ingress
 * ($NOLI_TEST_INGRESS) and writes the preface the core writes after a
 * granted CONNECT, then hands the connected AF_UNIX stream to the caller
 * (blocking, close-on-exec), as the ABI specifies. Only dials to
 * $NOLI_TEST_INSTANCE succeed; others fail with NOT_PAIRED (-5). The ABI
 * version comes from MOBILE_C_ABI (-DNOLI_TEST_MESH_ABI, see run.sh).
 */
#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <unistd.h>

static int32_t fail(char *err, size_t err_len, int32_t status, const char *message) {
    if (err != NULL && err_len > 0) {
        snprintf(err, err_len, "%s", message);
    }
    return status;
}

uint32_t noli_mesh_abi_version(void) { return NOLI_TEST_MESH_ABI; }

int32_t noli_mesh_wait_ready(uint64_t handle, const char *instance_id, uint32_t timeout_ms, char *err, size_t err_len) {
    (void)timeout_ms;
    if (instance_id == NULL) return fail(err, err_len, -1, "invalid argument");
    if (handle == 0) return fail(err, err_len, -2, "unknown or closed handle");
    const char *paired = getenv("NOLI_TEST_INSTANCE");
    if (paired == NULL) return fail(err, err_len, -4, "node is not online");
    if (strcmp(instance_id, paired) != 0) return fail(err, err_len, -5, "outgoing paired server required");
    return 0;
}

int32_t noli_mesh_dial(uint64_t handle, const char *instance_id, int32_t *out_fd, char *err, size_t err_len) {
    if (out_fd == NULL || instance_id == NULL) return fail(err, err_len, -1, "invalid argument");
    *out_fd = -1;
    if (handle == 0) return fail(err, err_len, -2, "unknown or closed handle");
    const char *ingress = getenv("NOLI_TEST_INGRESS");
    const char *paired = getenv("NOLI_TEST_INSTANCE");
    if (ingress == NULL || paired == NULL) return fail(err, err_len, -4, "node is not online");
    if (strcmp(instance_id, paired) != 0) return fail(err, err_len, -5, "outgoing paired server required");

    int fd = socket(AF_UNIX, SOCK_STREAM, 0);
    if (fd < 0) return fail(err, err_len, -9, "socket failed");
    fcntl(fd, F_SETFD, FD_CLOEXEC);
#ifdef SO_NOSIGPIPE
    int one = 1;
    setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &one, sizeof one);
#endif
    struct sockaddr_un address;
    memset(&address, 0, sizeof address);
    address.sun_family = AF_UNIX;
    snprintf(address.sun_path, sizeof address.sun_path, "%s", ingress);
    if (connect(fd, (struct sockaddr *)&address, sizeof address) != 0) {
        close(fd);
        return fail(err, err_len, -6, "peer is offline");
    }
    char preface[128];
    int length = snprintf(preface, sizeof preface, "{\"version\":1,\"controller_id\":\"%064llx\"}\n", (unsigned long long)handle);
    if (write(fd, preface, (size_t)length) != length) {
        close(fd);
        return fail(err, err_len, -6, "peer closed the tunnel");
    }
    *out_fd = fd;
    return 0;
}
