/* SPDX-License-Identifier: GPL-2.0-or-later */
/*
 * cr3_isobmff.c - Freestanding C99 ISOBMFF parser for Canon .CR3 files.
 *
 * Extracts:
 *   - moov/uuid(Canon)/CMT1, CMT2, CMT3 byte ranges (TIFF/Exif/MakerNotes)
 *   - Full-sensor CRAW track (n_planes == 4) CMP1 codec parameters, CDI1 areas,
 *     and sample offset/size from stsz + co64 (or stco).
 *
 * Rejects lossy C-RAW (CMP1.image_levels > 0) with CR3_ERR_UNSUPPORTED_CRAW.
 *
 * Box layout, CMP1 codec fields, and CDI1/IAD1 area offsets reference LibRaw
 * src/metadata/cr3_parser.cpp (LGPL-2.1 / CDDL-1.0).
 */

#include "cr3_lossless.h"
#include <string.h>

#define CR3_MAX_NESTING 16

static const uint8_t CR3_UUID_CANON[16] = {
    0x85, 0xc0, 0xb6, 0x87, 0x82, 0x0f, 0x11, 0xe0,
    0x81, 0x11, 0xf4, 0xce, 0x46, 0x2b, 0x6a, 0x48
};

static uint16_t be16(const uint8_t *p)
{
    return (uint16_t)(((uint16_t)p[0] << 8) | (uint16_t)p[1]);
}

static uint32_t be32(const uint8_t *p)
{
    return ((uint32_t)p[0] << 24) |
           ((uint32_t)p[1] << 16) |
           ((uint32_t)p[2] << 8)  |
           (uint32_t)p[3];
}

static uint64_t be64(const uint8_t *p)
{
    return ((uint64_t)be32(p) << 32) | (uint64_t)be32(p + 4);
}

static cr3_area_t read_canon_area(const uint8_t *p)
{
    cr3_area_t a;
    a.left   = be16(p + 0);
    a.top    = be16(p + 2);
    a.right  = be16(p + 4);
    a.bottom = be16(p + 6);
    return a;
}

static cr3_err_t io_read_at(const cr3_io_t *io, uint64_t off, void *buf, size_t len)
{
    size_t got = 0;
    if (io->seek(io->ctx, off) != 0)
        return CR3_ERR_IO;
    if (io->read(io->ctx, buf, len, &got) != 0 || got != len)
        return CR3_ERR_IO;
    return CR3_OK;
}

typedef struct track_state {
    int is_vide;
    int is_meta;
    int is_craw;
    int is_jpeg_entry;
    int is_ctmd_entry;
    int has_cmp1;
    int has_cdi1;
    cr3_cmp1_t cmp1;
    cr3_area_t recommended_area;
    cr3_area_t left_ob;
    cr3_area_t upper_ob;
    cr3_area_t active_area;
    uint64_t first_sample_size;
    uint64_t first_chunk_offset;
} track_state_t;

typedef struct parse_ctx {
    const cr3_io_t *io;
    uint64_t file_size;
    cr3_info_t *info;
    track_state_t cur_track;
    uint64_t best_raw_bits;
    int found_raw_track;
    int found_craw_lossy;
    int saw_ftyp;
} parse_ctx_t;

static cr3_err_t parse_cmp1_bytes(const uint8_t *buf, size_t len, cr3_cmp1_t *out)
{
    if (len < 32)
        return CR3_ERR_FORMAT;

    memset(out, 0, sizeof(*out));
    out->version       = be16(buf + 4);
    out->f_width       = be32(buf + 8);
    out->f_height      = be32(buf + 12);
    out->tile_width    = be32(buf + 16);
    out->tile_height   = be32(buf + 20);
    out->n_bits        = buf[24];
    out->n_planes      = (uint8_t)(buf[25] >> 4);
    out->cfa_layout    = (uint8_t)(buf[25] & 0x0f);
    out->enc_type      = (uint8_t)(buf[26] >> 4);
    out->image_levels  = (uint8_t)(buf[26] & 0x0f);
    out->has_tile_cols = (uint8_t)(buf[27] >> 7);
    out->has_tile_rows = (uint8_t)((buf[27] >> 6) & 1);
    out->mdat_hdr_size = be32(buf + 28);
    out->median_bits   = out->n_bits;

    if (len >= 57 && (buf[32] >> 7) && out->n_planes == 4) {
        if ((buf[56] >> 6) & 1) {
            if (len >= 85)
                out->median_bits = buf[84];
        }
    }

    if ((out->version != 0x100 && out->version != 0x200) || out->mdat_hdr_size == 0)
        return CR3_ERR_FORMAT;

    if (out->enc_type == 1) {
        if (out->n_bits > 15)
            return CR3_ERR_UNSUPPORTED_CODEC;
    } else {
        if ((out->enc_type != 0 && out->enc_type != 3) || out->n_bits > 14)
            return CR3_ERR_UNSUPPORTED_CODEC;
    }

    if (out->n_planes == 1) {
        if (out->cfa_layout != 0 || out->enc_type != 0 || out->n_bits != 8)
            return CR3_ERR_FORMAT;
    } else if (out->n_planes == 4) {
        if ((out->f_width & 1u) || (out->f_height & 1u) ||
            (out->tile_width & 1u) || (out->tile_height & 1u) ||
            out->cfa_layout > 3 || out->n_bits == 8) {
            return CR3_ERR_FORMAT;
        }
    } else {
        return CR3_ERR_UNSUPPORTED_CODEC;
    }

    if (out->tile_width == 0 || out->tile_height == 0 ||
        out->tile_width > out->f_width || out->tile_height > out->f_height)
        return CR3_ERR_FORMAT;

    if (out->image_levels > 3 || out->has_tile_cols > 1 || out->has_tile_rows > 1)
        return CR3_ERR_FORMAT;

    return CR3_OK;
}

static void commit_track(parse_ctx_t *ctx)
{
    const track_state_t *t = &ctx->cur_track;
    if (t->is_meta && t->is_ctmd_entry &&
        t->first_sample_size > 0 && t->first_chunk_offset > 0 &&
        ctx->info->ctmd.size == 0) {
        ctx->info->ctmd.offset = t->first_chunk_offset;
        ctx->info->ctmd.size = t->first_sample_size;
        return;
    }

    if (!t->is_vide || !t->is_craw || t->is_jpeg_entry || !t->has_cmp1)
        return;
    if (t->cmp1.n_planes != 4)
        return;
    if (t->first_sample_size == 0 || t->first_chunk_offset == 0)
        return;

    /* Select the highest-bitcount 4-plane CRAW track (skips 1/4-res RAW previews). */
    uint64_t bits = (uint64_t)t->cmp1.n_bits * (uint64_t)t->cmp1.f_width * (uint64_t)t->cmp1.f_height;
    if (bits <= ctx->best_raw_bits)
        return;
    ctx->best_raw_bits = bits;

    if (t->cmp1.image_levels > 0) {
        ctx->found_craw_lossy = 1;
        ctx->found_raw_track = 0;
        ctx->info->has_cmp1 = 0;
        ctx->info->has_cdi1 = 0;
        ctx->info->raw_offset = 0;
        ctx->info->raw_size = 0;
        return;
    }

    ctx->found_craw_lossy = 0;
    ctx->found_raw_track = 1;
    ctx->info->cmp1 = t->cmp1;
    ctx->info->has_cmp1 = 1;
    ctx->info->raw_offset = t->first_chunk_offset;
    ctx->info->raw_size = t->first_sample_size;
    if (t->has_cdi1) {
        ctx->info->has_cdi1 = 1;
        ctx->info->recommended_area = t->recommended_area;
        ctx->info->left_ob = t->left_ob;
        ctx->info->upper_ob = t->upper_ob;
        ctx->info->active_area = t->active_area;
    } else {
        ctx->info->has_cdi1 = 0;
    }
}

static int fourcc_eq(const uint8_t type[4], const char lit[5])
{
    return type[0] == (uint8_t)lit[0] &&
           type[1] == (uint8_t)lit[1] &&
           type[2] == (uint8_t)lit[2] &&
           type[3] == (uint8_t)lit[3];
}

static cr3_err_t parse_box_list(parse_ctx_t *ctx, uint64_t list_off, uint64_t list_size,
                                int depth, const char *parent_fourcc)
{
    if (depth >= CR3_MAX_NESTING)
        return CR3_ERR_FORMAT;

    uint64_t pos = list_off;
    uint64_t end = list_off + list_size;
    if (end < list_off || end > ctx->file_size)
        return CR3_ERR_FORMAT;

    while (pos + 8 <= end) {
        uint8_t hdr[16];
        cr3_err_t err = io_read_at(ctx->io, pos, hdr, 8);
        if (err != CR3_OK)
            return err;

        uint32_t sz32 = be32(hdr);
        const uint8_t *type = hdr + 4;
        uint64_t box_size = sz32;
        uint64_t hdr_size = 8;

        if (sz32 == 0) {
            if (depth != 0)
                return CR3_ERR_FORMAT;
            box_size = end - pos;
        } else if (sz32 == 1) {
            if (pos + 16 > end)
                return CR3_ERR_FORMAT;
            err = io_read_at(ctx->io, pos + 8, hdr + 8, 8);
            if (err != CR3_OK)
                return err;
            box_size = be64(hdr + 8);
            hdr_size = 16;
            if (box_size < 16)
                return CR3_ERR_FORMAT;
        } else if (sz32 < 8) {
            return CR3_ERR_FORMAT;
        }

        if (box_size > end - pos)
            return CR3_ERR_FORMAT;

        uint64_t content_off = pos + hdr_size;
        uint64_t content_size = box_size - hdr_size;

        if (depth == 0 && fourcc_eq(type, "ftyp")) {
            ctx->saw_ftyp = 1;
        } else if (fourcc_eq(type, "moov") || fourcc_eq(type, "mdia") ||
                   fourcc_eq(type, "minf") || fourcc_eq(type, "stbl")) {
            err = parse_box_list(ctx, content_off, content_size, depth + 1, (const char *)type);
            if (err != CR3_OK)
                return err;
        } else if (fourcc_eq(type, "trak")) {
            memset(&ctx->cur_track, 0, sizeof(ctx->cur_track));
            err = parse_box_list(ctx, content_off, content_size, depth + 1, "trak");
            if (err != CR3_OK)
                return err;
            commit_track(ctx);
        } else if (parent_fourcc && memcmp(parent_fourcc, "moov", 4) == 0 && fourcc_eq(type, "uuid")) {
            if (content_size >= 16) {
                uint8_t uuid[16];
                err = io_read_at(ctx->io, content_off, uuid, 16);
                if (err != CR3_OK)
                    return err;
                if (memcmp(uuid, CR3_UUID_CANON, 16) == 0) {
                    err = parse_box_list(ctx, content_off + 16, content_size - 16, depth + 1, "uuid");
                    if (err != CR3_OK)
                        return err;
                }
            }
        } else if (parent_fourcc && memcmp(parent_fourcc, "uuid", 4) == 0) {
            if (fourcc_eq(type, "CMT1")) {
                ctx->info->cmt1.offset = content_off;
                ctx->info->cmt1.size = content_size;
            } else if (fourcc_eq(type, "CMT2")) {
                ctx->info->cmt2.offset = content_off;
                ctx->info->cmt2.size = content_size;
            } else if (fourcc_eq(type, "CMT3")) {
                ctx->info->cmt3.offset = content_off;
                ctx->info->cmt3.size = content_size;
            }
        } else if (fourcc_eq(type, "hdlr")) {
            if (content_size >= 12) {
                uint8_t hdlr_type[4];
                err = io_read_at(ctx->io, content_off + 8, hdlr_type, 4);
                if (err != CR3_OK)
                    return err;
                if (fourcc_eq(hdlr_type, "vide"))
                    ctx->cur_track.is_vide = 1;
                else if (fourcc_eq(hdlr_type, "meta"))
                    ctx->cur_track.is_meta = 1;
            }
        } else if (fourcc_eq(type, "stsd")) {
            if ((ctx->cur_track.is_vide || ctx->cur_track.is_meta) && content_size >= 16) {
                uint8_t entry_fourcc[4];
                err = io_read_at(ctx->io, content_off + 12, entry_fourcc, 4);
                if (err != CR3_OK)
                    return err;
                if (ctx->cur_track.is_vide && fourcc_eq(entry_fourcc, "CRAW")) {
                    ctx->cur_track.is_craw = 1;
                    err = parse_box_list(ctx, content_off + 8, content_size - 8, depth + 1, "stsd");
                    if (err != CR3_OK)
                        return err;
                } else if (ctx->cur_track.is_meta && fourcc_eq(entry_fourcc, "CTMD")) {
                    ctx->cur_track.is_ctmd_entry = 1;
                }
            }
        } else if (fourcc_eq(type, "CRAW")) {
            /* VisualSampleEntry-like CRAW header: 78 bytes + 4-byte Canon prefix = 82 bytes before sub-boxes. */
            if (content_size > 82) {
                err = parse_box_list(ctx, content_off + 82, content_size - 82, depth + 1, "CRAW");
                if (err != CR3_OK)
                    return err;
            }
        } else if (parent_fourcc && memcmp(parent_fourcc, "CRAW", 4) == 0 && fourcc_eq(type, "JPEG")) {
            ctx->cur_track.is_jpeg_entry = 1;
        } else if (parent_fourcc && memcmp(parent_fourcc, "CRAW", 4) == 0 && fourcc_eq(type, "CMP1")) {
            uint8_t cmp1_buf[85];
            size_t to_read = content_size > sizeof(cmp1_buf) ? sizeof(cmp1_buf) : (size_t)content_size;
            memset(cmp1_buf, 0, sizeof(cmp1_buf));
            if (to_read < 32)
                return CR3_ERR_FORMAT;
            err = io_read_at(ctx->io, content_off, cmp1_buf, to_read);
            if (err != CR3_OK)
                return err;
            err = parse_cmp1_bytes(cmp1_buf, to_read, &ctx->cur_track.cmp1);
            if (err != CR3_OK)
                return err;
            ctx->cur_track.has_cmp1 = 1;
        } else if (parent_fourcc && memcmp(parent_fourcc, "CRAW", 4) == 0 && fourcc_eq(type, "CDI1")) {
            if (content_size >= 60) {
                uint8_t cdi1[60];
                err = io_read_at(ctx->io, content_off, cdi1, 60);
                if (err != CR3_OK)
                    return err;
                if (memcmp(cdi1 + 8, "IAD1", 4) == 0 && be64(cdi1) == 0x38) {
                    ctx->cur_track.recommended_area = read_canon_area(cdi1 + 12 + 2 * 8);
                    ctx->cur_track.left_ob          = read_canon_area(cdi1 + 12 + 3 * 8);
                    ctx->cur_track.upper_ob         = read_canon_area(cdi1 + 12 + 4 * 8);
                    ctx->cur_track.active_area      = read_canon_area(cdi1 + 12 + 5 * 8);
                    ctx->cur_track.has_cdi1 = 1;
                }
            }
        } else if (fourcc_eq(type, "stsz")) {
            if (content_size >= 12) {
                uint8_t stsz[16];
                size_t need = content_size >= 16 ? 16 : 12;
                err = io_read_at(ctx->io, content_off, stsz, need);
                if (err != CR3_OK)
                    return err;
                uint32_t sample_size = be32(stsz + 4);
                uint32_t entries = be32(stsz + 8);
                if (sample_size > 0) {
                    ctx->cur_track.first_sample_size = sample_size;
                } else if (entries >= 1 && need == 16) {
                    ctx->cur_track.first_sample_size = be32(stsz + 12);
                }
            }
        } else if (fourcc_eq(type, "co64")) {
            if (content_size >= 16) {
                uint8_t co64[16];
                err = io_read_at(ctx->io, content_off, co64, 16);
                if (err != CR3_OK)
                    return err;
                uint32_t entries = be32(co64 + 4);
                if (entries >= 1)
                    ctx->cur_track.first_chunk_offset = be64(co64 + 8);
            }
        } else if (fourcc_eq(type, "stco")) {
            if (content_size >= 12) {
                uint8_t stco[12];
                err = io_read_at(ctx->io, content_off, stco, 12);
                if (err != CR3_OK)
                    return err;
                uint32_t entries = be32(stco + 4);
                if (entries >= 1)
                    ctx->cur_track.first_chunk_offset = be32(stco + 8);
            }
        }

        pos += box_size;
    }

    return CR3_OK;
}

cr3_err_t cr3_parse_header(const cr3_io_t *io, cr3_info_t *out_info)
{
    if (!io || !io->read || !io->seek || !io->size || !out_info)
        return CR3_ERR_ARG;

    memset(out_info, 0, sizeof(*out_info));

    uint64_t fsz = io->size(io->ctx);
    if (fsz < 16)
        return CR3_ERR_FORMAT;

    parse_ctx_t ctx;
    memset(&ctx, 0, sizeof(ctx));
    ctx.io = io;
    ctx.file_size = fsz;
    ctx.info = out_info;

    cr3_err_t err = parse_box_list(&ctx, 0, fsz, 0, NULL);
    if (err != CR3_OK)
        return err;

    if (!ctx.saw_ftyp)
        return CR3_ERR_FORMAT;

    if (ctx.found_raw_track) {
        (void)cr3_parse_metadata(io, out_info);
        return CR3_OK;
    }

    if (ctx.found_craw_lossy)
        return CR3_ERR_UNSUPPORTED_CRAW;

    return CR3_ERR_NO_RAW_TRACK;
}
