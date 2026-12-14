/* Thin libjpeg boundary: no callbacks or longjmp across Rust frames. */
#include <stdio.h>
#include <stddef.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <setjmp.h>
#include <limits.h>
#include <jpeglib.h>

struct err_state { struct jpeg_error_mgr base; jmp_buf jump; };
static void fail(j_common_ptr c) {
    struct err_state *e = (struct err_state *)c->err;
    longjmp(e->jump, 1);
}
static void strict_message(j_common_ptr c, int level) {
    if (level < 0) fail(c);
}
struct enc_state {
    struct jpeg_compress_struct c;
    struct err_state e;
    unsigned char *buf;
    unsigned long len;
};
int astra_jpeg_encode(const uint8_t *rgb, uint32_t w, uint32_t h,
                      uint8_t **out, size_t *len) {
    if (!rgb || !out || !len || !w || !h) return 1;
    *out = NULL; *len = 0;
    struct enc_state *s = calloc(1, sizeof(*s));
    if (!s) return 1;
    s->c.err = jpeg_std_error(&s->e.base);
    s->e.base.error_exit = fail;
    if (setjmp(s->e.jump)) {
        jpeg_destroy_compress(&s->c); free(s->buf); free(s); return 1;
    }
    jpeg_create_compress(&s->c);
    jpeg_mem_dest(&s->c, &s->buf, &s->len);
    s->c.image_width = w; s->c.image_height = h;
    s->c.input_components = 3; s->c.in_color_space = JCS_RGB;
    jpeg_set_defaults(&s->c);
    jpeg_set_quality(&s->c, 80, TRUE);
    jpeg_start_compress(&s->c, TRUE);
    while (s->c.next_scanline < h) {
        JSAMPROW row = (JSAMPROW)(rgb + (size_t)s->c.next_scanline * w * 3);
        jpeg_write_scanlines(&s->c, &row, 1);
    }
    jpeg_finish_compress(&s->c);
    jpeg_destroy_compress(&s->c);
    *out = s->buf; *len = (size_t)s->len; free(s); return 0;
}
struct dec_state {
    struct jpeg_decompress_struct c;
    struct err_state e;
    uint8_t *buf;
};
int astra_jpeg_decode(const uint8_t *data, size_t len, uint8_t **out,
                      uint32_t *w, uint32_t *h, size_t *out_len) {
    if (!data || !len || len > ULONG_MAX || !out || !w || !h || !out_len) return 1;
    *out = NULL; *out_len = 0;
    struct dec_state *s = calloc(1, sizeof(*s));
    if (!s) return 1;
    s->c.err = jpeg_std_error(&s->e.base);
    s->e.base.error_exit = fail;
    if (setjmp(s->e.jump)) {
        jpeg_destroy_decompress(&s->c); free(s->buf); free(s); return 1;
    }
    s->e.base.emit_message = strict_message;
    jpeg_create_decompress(&s->c);
    jpeg_mem_src(&s->c, data, (unsigned long)len);
    jpeg_read_header(&s->c, TRUE);
    s->c.out_color_space = JCS_RGB;
    jpeg_start_decompress(&s->c);
    size_t width = s->c.output_width, height = s->c.output_height;
    if (!width || !height || width > 178956970 / height || s->c.output_components != 3) {
        jpeg_destroy_decompress(&s->c); free(s); return 1;
    }
    size_t n = width * height * 3;
    s->buf = malloc(n);
    if (!s->buf) { jpeg_destroy_decompress(&s->c); free(s); return 1; }
    while (s->c.output_scanline < height) {
        JSAMPROW row = s->buf + (size_t)s->c.output_scanline * width * 3;
        jpeg_read_scanlines(&s->c, &row, 1);
    }
    jpeg_finish_decompress(&s->c);
    jpeg_destroy_decompress(&s->c);
    *out = s->buf; *w = (uint32_t)width; *h = (uint32_t)height; *out_len = n;
    free(s); return 0;
}
void astra_jpeg_free(void *p) { free(p); }
