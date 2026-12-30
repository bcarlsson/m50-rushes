/* SPDX-License-Identifier: GPL-2.0-or-later */
/*
 * cr3_meta.c - Freestanding C99 TIFF/Exif/Canon MakerNotes parser for CR3 CMT1-3 boxes.
 *
 * Canon ColorData (0x4001) and SensorInfo (0x00E0) table offsets reference LibRaw
 * src/metadata/canon.cpp (LGPL-2.1 / CDDL-1.0).
 */

#include "cr3_lossless.h"
#include <string.h>

typedef struct tiff_reader {
    const cr3_io_t *io;
    uint64_t base;
    uint64_t size;
    int big_endian;
} tiff_reader_t;

static uint16_t rd16(const uint8_t *p, int be)
{
    return be ? (uint16_t)(((uint16_t)p[0] << 8) | p[1])
              : (uint16_t)(((uint16_t)p[1] << 8) | p[0]);
}

static uint32_t rd32(const uint8_t *p, int be)
{
    return be ? (((uint32_t)p[0] << 24) | ((uint32_t)p[1] << 16) | ((uint32_t)p[2] << 8) | p[3])
              : (((uint32_t)p[3] << 24) | ((uint32_t)p[2] << 16) | ((uint32_t)p[1] << 8) | p[0]);
}

static int tiff_read_at(const tiff_reader_t *r, uint64_t rel_off, void *buf, size_t len)
{
    if (rel_off > r->size || len > r->size - rel_off)
        return -1;
    size_t got = 0;
    if (r->io->seek(r->io->ctx, r->base + rel_off) != 0)
        return -1;
    if (r->io->read(r->io->ctx, buf, len, &got) != 0 || got != len)
        return -1;
    return 0;
}

static int tiff_init(const cr3_io_t *io, cr3_slice_t slice, tiff_reader_t *out, uint64_t *ifd_off)
{
    if (slice.size < 8)
        return -1;

    uint8_t hdr[8];
    out->io = io;
    out->base = slice.offset;
    out->size = slice.size;
    out->big_endian = 0;

    if (tiff_read_at(out, 0, hdr, 8) != 0)
        return -1;

    if (hdr[0] == 'I' && hdr[1] == 'I')
        out->big_endian = 0;
    else if (hdr[0] == 'M' && hdr[1] == 'M')
        out->big_endian = 1;
    else
        return -1;

    if (rd16(hdr + 2, out->big_endian) != 0x002Au)
        return -1;

    uint32_t off = rd32(hdr + 4, out->big_endian);
    if ((uint64_t)off + 2u > slice.size)
        return -1;

    *ifd_off = off;
    return 0;
}

/* Reads tag value or offset. For inline SHORT (<=2), returns first SHORT in *val_or_off. */
static int ifd_find_tag(const tiff_reader_t *r, uint64_t ifd_off, uint16_t target_tag,
                        uint16_t *out_type, uint32_t *out_count, uint32_t *out_val_off,
                        int *out_is_inline)
{
    uint8_t cnt_buf[2];
    if (tiff_read_at(r, ifd_off, cnt_buf, 2) != 0)
        return 0;

    uint16_t n = rd16(cnt_buf, r->big_endian);
    if (n > 512)
        n = 512;

    for (uint16_t i = 0; i < n; i++) {
        uint8_t e[12];
        if (tiff_read_at(r, ifd_off + 2u + (uint64_t)i * 12u, e, 12) != 0)
            return 0;

        uint16_t tag = rd16(e, r->big_endian);
        if (tag != target_tag)
            continue;

        uint16_t type = rd16(e + 2, r->big_endian);
        uint32_t count = rd32(e + 4, r->big_endian);
        *out_type = type;
        *out_count = count;

        size_t elem_sz = 1;
        if (type == 3) elem_sz = 2;
        else if (type == 4 || type == 9) elem_sz = 4;
        else if (type == 5 || type == 10) elem_sz = 8;

        uint64_t total_bytes = (uint64_t)count * elem_sz;
        if (total_bytes <= 4) {
            *out_is_inline = 1;
            *out_val_off = (type == 3 && count <= 2) ? (uint32_t)rd16(e + 8, r->big_endian)
                                                   : rd32(e + 8, r->big_endian);
        } else {
            *out_is_inline = 0;
            *out_val_off = rd32(e + 8, r->big_endian);
        }
        return 1;
    }
    return 0;
}

static void read_ascii_tag(const tiff_reader_t *r, uint64_t ifd_off, uint16_t tag,
                           char *dst, size_t dst_cap)
{
    uint16_t type = 0;
    uint32_t count = 0, val_off = 0;
    int is_inline = 0;

    if (!ifd_find_tag(r, ifd_off, tag, &type, &count, &val_off, &is_inline))
        return;
    if (type != 2 || count == 0 || is_inline)
        return;

    size_t n = count < (dst_cap - 1) ? (size_t)count : (dst_cap - 1);
    if (tiff_read_at(r, val_off, dst, n) == 0)
        dst[n] = '\0';
}

static int read_u16_word(const tiff_reader_t *r, uint64_t base_off, uint32_t word_idx, uint16_t *out)
{
    uint8_t b[2];
    if (tiff_read_at(r, base_off + (uint64_t)word_idx * 2u, b, 2) != 0)
        return -1;
    *out = rd16(b, r->big_endian);
    return 0;
}

static void parse_cmt1(const cr3_io_t *io, cr3_slice_t slice, cr3_meta_t *meta)
{
    tiff_reader_t r;
    uint64_t ifd = 0;
    if (tiff_init(io, slice, &r, &ifd) != 0)
        return;

    uint16_t type = 0;
    uint32_t count = 0, val = 0;
    int is_inline = 0;
    if (ifd_find_tag(&r, ifd, 0x0112, &type, &count, &val, &is_inline) && is_inline) {
        if (val >= 1 && val <= 8)
            meta->orientation = (uint16_t)val;
    }

    read_ascii_tag(&r, ifd, 0x0110, meta->model, sizeof(meta->model));
}

static void parse_cmt2(const cr3_io_t *io, cr3_slice_t slice, cr3_meta_t *meta)
{
    tiff_reader_t r;
    uint64_t ifd = 0;
    if (tiff_init(io, slice, &r, &ifd) != 0)
        return;

    read_ascii_tag(&r, ifd, 0x9003, meta->datetime, sizeof(meta->datetime));

    /* ISO: 0x8827 (SHORT) is capped at 65535; above that 0x8832 RecommendedExposureIndex (LONG) holds it */
    uint16_t type = 0;
    uint32_t count = 0, val = 0;
    int is_inline = 0;
    if (ifd_find_tag(&r, ifd, 0x8827, &type, &count, &val, &is_inline) && is_inline &&
        (type == 3 || type == 4) && count >= 1)
        meta->iso = type == 3 ? (val & 0xFFFFu) : val;
    if ((meta->iso == 0 || meta->iso == 65535u) &&
        ifd_find_tag(&r, ifd, 0x8832, &type, &count, &val, &is_inline) && is_inline &&
        type == 4 && count == 1 && val != 0)
        meta->iso = val;
}

static void parse_color_data(const tiff_reader_t *r, uint64_t base_off, uint32_t len, cr3_meta_t *meta)
{
    if (len < 128)
        return;

    uint16_t subver = 0;
    if (read_u16_word(r, base_off, 0, &subver) != 0)
        return;
    meta->color_data_subver = subver;

    uint32_t wb_word = 0;
    uint32_t black_word = 0;
    uint32_t white_word = 0;

    switch (len) {
    case 1820: /* EOS M50 (subver 16) */
    case 1824: /* EOS R / Ra (subver 17) */
    case 1816: /* EOS RP / 250D / M6II / M200 / 850D (subver 18-19) */
        wb_word    = 0x0047u;
        black_word = 0x0047u + 0x02d1u;
        white_word = 0x0047u + 0x02d5u;
        break;
    case 1770:
    case 2024:
    case 3656: /* ColorDataVer 10 (R5 / R6 / 1DX3) */
        wb_word    = 0x0055u;
        black_word = 0x0055u + 0x02d1u;
        white_word = 0x0055u + 0x02d5u;
        break;
    case 3778: /* ColorDataVer 11 */
    case 3973:
        wb_word    = 0x0069u;
        black_word = 0x0069u + 0x0213u;
        white_word = 0x0069u + 0x0217u;
        break;
    case 1312:
    case 1313:
    case 1316:
    case 1506:
    case 1560:
    case 1592:
    case 1353:
    case 1602:
        wb_word = 0x003fu;
        break;
    default:
        return;
    }

    if (wb_word + 4u <= len) {
        uint16_t w[4];
        if (read_u16_word(r, base_off, wb_word + 0, &w[0]) == 0 &&
            read_u16_word(r, base_off, wb_word + 1, &w[1]) == 0 &&
            read_u16_word(r, base_off, wb_word + 2, &w[2]) == 0 &&
            read_u16_word(r, base_off, wb_word + 3, &w[3]) == 0) {
            uint16_t r_val = w[0], g1 = w[1], g2 = w[2], b_val = w[3];
            uint16_t g_diff = g1 >= g2 ? (uint16_t)(g1 - g2) : (uint16_t)(g2 - g1);
            if (g1 >= 512u && g1 <= 4096u &&
                g2 >= 512u && g2 <= 4096u &&
                g_diff <= 64u &&
                r_val >= g1 / 4u && r_val <= g1 * 8u &&
                b_val >= g1 / 4u && b_val <= g1 * 8u) {
                meta->wb_rggb[0] = r_val;
                meta->wb_rggb[1] = g1;
                meta->wb_rggb[2] = g2;
                meta->wb_rggb[3] = b_val;
                meta->has_wb = 1;
            }
        }
    }

    if (black_word && black_word + 4u <= len) {
        uint16_t b[4];
        if (read_u16_word(r, base_off, black_word + 0, &b[0]) == 0 &&
            read_u16_word(r, base_off, black_word + 1, &b[1]) == 0 &&
            read_u16_word(r, base_off, black_word + 2, &b[2]) == 0 &&
            read_u16_word(r, base_off, black_word + 3, &b[3]) == 0) {
            meta->black_rggb[0] = b[0];
            meta->black_rggb[1] = b[1];
            meta->black_rggb[2] = b[2];
            meta->black_rggb[3] = b[3];
            meta->has_black = 1;
        }
    }

    if (white_word && white_word + 2u <= len) {
        uint16_t nw = 0, sw = 0;
        if (read_u16_word(r, base_off, white_word + 0, &nw) == 0 &&
            read_u16_word(r, base_off, white_word + 1, &sw) == 0) {
            meta->normal_white = nw;
            meta->specular_white = sw;
            meta->has_white = 1;
        }
    }
}

static void parse_makernote_ifd(const cr3_io_t *io, cr3_slice_t slice, cr3_meta_t *meta)
{
    tiff_reader_t r;
    uint64_t ifd = 0;
    if (tiff_init(io, slice, &r, &ifd) != 0)
        return;

    uint16_t type = 0;
    uint32_t count = 0, val_off = 0;
    int is_inline = 0;

    /* Canon SensorInfo (0x00E0): 13+ uint16s */
    if (ifd_find_tag(&r, ifd, 0x00E0, &type, &count, &val_off, &is_inline) &&
        !is_inline && type == 3 && count >= 13) {
        uint8_t s[26];
        if (tiff_read_at(&r, val_off, s, sizeof(s)) == 0) {
            meta->sensor_crop.left   = rd16(s + 10, r.big_endian);
            meta->sensor_crop.top    = rd16(s + 12, r.big_endian);
            meta->sensor_crop.right  = rd16(s + 14, r.big_endian);
            meta->sensor_crop.bottom = rd16(s + 16, r.big_endian);
            meta->sensor_ob_left     = rd16(s + 18, r.big_endian);
            meta->sensor_ob_right    = rd16(s + 22, r.big_endian);
            meta->has_sensor_info    = 1;
        }
    }

    /* Canon ColorData (0x4001) */
    if (ifd_find_tag(&r, ifd, 0x4001, &type, &count, &val_off, &is_inline) &&
        !is_inline && type == 3 && count >= 128) {
        parse_color_data(&r, val_off, count, meta);
    }
}

static void parse_ctmd(const cr3_io_t *io, cr3_slice_t slice, cr3_meta_t *meta)
{
    uint64_t rel = 0;
    while (rel + 6u <= slice.size) {
        uint8_t hdr[6];
        size_t got = 0;
        if (io->seek(io->ctx, slice.offset + rel) != 0 ||
            io->read(io->ctx, hdr, sizeof(hdr), &got) != 0 ||
            got != sizeof(hdr)) {
            break;
        }
        uint32_t sz_item = rd32(hdr, 0);
        uint16_t t_item = rd16(hdr + 4, 0);
        if (sz_item < 6u || sz_item > slice.size - rel)
            break;

        if (t_item == 7u || t_item == 8u) {
            uint64_t box = rel + 12u;
            while (box + 8u <= rel + sz_item) {
                uint8_t bhdr[8];
                if (io->seek(io->ctx, slice.offset + box) != 0 ||
                    io->read(io->ctx, bhdr, sizeof(bhdr), &got) != 0 ||
                    got != sizeof(bhdr)) {
                    break;
                }
                uint32_t ltag = rd32(bhdr, 0);
                uint32_t tag = rd32(bhdr + 4, 0);
                if (ltag < 8u || ltag > (rel + sz_item) - box)
                    break;
                if (tag == 0x927Cu && ltag >= 16u) {
                    cr3_slice_t mk;
                    mk.offset = slice.offset + box + 8u;
                    mk.size = (uint64_t)(ltag - 8u);
                    parse_makernote_ifd(io, mk, meta);
                }
                box += ltag;
            }
        }
        rel += sz_item;
    }
}

cr3_err_t cr3_parse_metadata(const cr3_io_t *io, cr3_info_t *info)
{
    if (!io || !io->read || !io->seek || !info)
        return CR3_ERR_ARG;

    memset(&info->meta, 0, sizeof(info->meta));
    info->meta.orientation = 1;

    if (info->cmt1.size >= 8)
        parse_cmt1(io, info->cmt1, &info->meta);
    if (info->cmt2.size >= 8)
        parse_cmt2(io, info->cmt2, &info->meta);
    if (info->cmt3.size >= 8)
        parse_makernote_ifd(io, info->cmt3, &info->meta);
    if (info->ctmd.size >= 12)
        parse_ctmd(io, info->ctmd, &info->meta);

    return CR3_OK;
}
