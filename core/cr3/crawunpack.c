/* SPDX-License-Identifier: GPL-2.0-or-later */
#include "crawunpack.h"
#include "cr3_lossless.h"
#include <stdlib.h>
#include <string.h>

/* The planes with the header that Canon's photo code would write before them. */
enum { HEADER = 12 + 4 * 24 };
typedef struct { uint8_t *data; size_t size, at; } mem_t;

static int mem_read(void *ctx, void *buf, size_t n, size_t *got)
{
    mem_t *m = ctx;
    *got = m->at >= m->size ? 0 : n < m->size - m->at ? n : m->size - m->at;
    memcpy(buf, m->data + m->at, *got);
    m->at += *got;
    return 0;
}
static int mem_seek(void *ctx, uint64_t at) { ((mem_t *)ctx)->at = (size_t)at; return 0; }
static uint64_t mem_size(void *ctx) { return ((mem_t *)ctx)->size; }
static void *get(void *ctx, size_t n) { (void)ctx; return malloc(n); }
static void put(void *ctx, void *p) { (void)ctx; free(p); }

typedef struct { uint16_t *out; int w; } rows_t;
static int row(void *ctx, uint32_t y, const uint16_t *px, uint32_t w)
{
    rows_t *r = ctx;
    memcpy(r->out + (size_t)y * r->w, px, w * sizeof *px);
    return 0;
}

static void be32(uint8_t *p, uint32_t v) { p[0] = v >> 24; p[1] = v >> 16; p[2] = v >> 8; p[3] = v; }

int craw_unpack(const uint8_t *const plane[4], const uint32_t size[4], int w, int h, int bits, int cfa, uint16_t *out)
{
    uint32_t total = 0;
    for (int i = 0; i < 4; i++) total += (size[i] + 7) & ~7u;
    mem_t m = {calloc(1, HEADER + total), HEADER + total, 0};
    if (!m.data) return CR3_ERR_NOMEM;
    uint8_t *p = m.data, *to = m.data + HEADER;
    be32(p, 0xFF010008); be32(p + 4, total);
    p += 12;
    for (uint32_t i = 0; i < 4; i++, p += 24) {
        uint32_t whole = (size[i] + 7) & ~7u;
        be32(p, 0xFF020008); be32(p + 4, whole); p[8] = (uint8_t)(i << 4 | 8);
        be32(p + 12, 0xFF030008); be32(p + 16, whole); be32(p + 20, 4u << 19 | (whole - size[i]));
        memcpy(to, plane[i], size[i]);
        to += whole;
    }
    cr3_info_t info;
    memset(&info, 0, sizeof info);
    info.has_cmp1 = 1;
    info.raw_size = m.size;
    info.cmp1.f_width = info.cmp1.tile_width = (uint32_t)w;
    info.cmp1.f_height = info.cmp1.tile_height = (uint32_t)h;
    info.cmp1.n_bits = info.cmp1.median_bits = (uint8_t)bits;
    info.cmp1.n_planes = 4;
    info.cmp1.cfa_layout = (uint8_t)cfa;
    info.cmp1.mdat_hdr_size = HEADER;
    cr3_io_t io = {&m, mem_read, mem_seek, mem_size};
    cr3_alloc_t alloc = {NULL, get, put};
    rows_t r = {out, w};
    int err = cr3_decode_lossless(&io, &alloc, &info, row, &r);
    free(m.data);
    return err;
}
