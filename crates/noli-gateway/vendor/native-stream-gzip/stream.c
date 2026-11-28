/* Noli-owned API adapter; compression is the bundled public zlib-ng source. */
#include <stdint.h>
#include <stdlib.h>
#include "zlib.h"

typedef struct {
    z_stream stream;
#if !defined(__linux__)
    gz_header header;
#endif
} noli_stream;

void *noli_stream_gzip_new(int level) {
    noli_stream *encoder = (noli_stream *)calloc(1, sizeof(*encoder));
    if (encoder == NULL)
        return NULL;
    if (deflateInit2(&encoder->stream, level, Z_DEFLATED, 31, 8, Z_DEFAULT_STRATEGY) != Z_OK) {
        free(encoder);
        return NULL;
    }
#if !defined(__linux__)
    /* The pinned wire profile is Linux even on a different build host.
     * Configure metadata before encoding; never rewrite compressed bytes.
     * Zeroed time/text/optional fields equal zlib-ng's default gzip header. */
    encoder->header.os = 3;
    if (deflateSetHeader(&encoder->stream, &encoder->header) != Z_OK) {
        deflateEnd(&encoder->stream);
        free(encoder);
        return NULL;
    }
#endif
    return encoder;
}

int noli_stream_gzip_step(void *opaque, const uint8_t *input, uint32_t input_length,
                         uint8_t *output, uint32_t output_length, int finish,
                         uint32_t *consumed, uint32_t *written) {
    noli_stream *encoder = (noli_stream *)opaque;
    encoder->stream.next_in = (Bytef *)input;
    encoder->stream.avail_in = input_length;
    encoder->stream.next_out = output;
    encoder->stream.avail_out = output_length;
    int result = deflate(&encoder->stream, finish ? Z_FINISH : Z_NO_FLUSH);
    *consumed = input_length - encoder->stream.avail_in;
    *written = output_length - encoder->stream.avail_out;
    /* Rust owns these slices, not the encoder. Do not retain their pointers
     * between calls, including errors/cancellation followed by deflateEnd. */
    encoder->stream.next_in = NULL;
    encoder->stream.avail_in = 0;
    encoder->stream.next_out = NULL;
    encoder->stream.avail_out = 0;
    return result;
}

void noli_stream_gzip_free(void *opaque) {
    noli_stream *encoder = (noli_stream *)opaque;
    deflateEnd(&encoder->stream);
    free(encoder);
}
