/* SPDX-License-Identifier: GPL-2.0-or-later */
/*
 * cr3_lossless.h - Standalone freestanding C99 parser & Lossless CRX (level-0)
 * decoder interface for Canon .CR3 files (EOS M50 / DIGIC 8 target).
 *
 * Explicitly supports Lossless RAW (CMP1 image_levels == 0) only; lossy
 * C-RAW (image_levels > 0) is rejected with CR3_ERR_UNSUPPORTED_CRAW.
 */

#ifndef CR3_LOSSLESS_H
#define CR3_LOSSLESS_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef enum cr3_err {
    CR3_OK = 0,
    CR3_ERR_ARG = -1,
    CR3_ERR_IO = -2,
    CR3_ERR_FORMAT = -3,
    CR3_ERR_NO_RAW_TRACK = -4,
    CR3_ERR_UNSUPPORTED_CRAW = -5,
    CR3_ERR_UNSUPPORTED_CODEC = -6,
    CR3_ERR_NOMEM = -7,
    CR3_ERR_NOT_IMPLEMENTED = -8
} cr3_err_t;

/* Callback-based I/O so the same C99 code runs on Linux and DryOS/FIO. */
typedef struct cr3_io {
    void *ctx;
    int (*read)(void *ctx, void *buf, size_t size, size_t *out_read);
    int (*seek)(void *ctx, uint64_t offset);
    uint64_t (*size)(void *ctx);
} cr3_io_t;

typedef struct cr3_alloc {
    void *ctx;
    void *(*alloc)(void *ctx, size_t size);
    void (*free)(void *ctx, void *ptr);
} cr3_alloc_t;

typedef struct cr3_area {
    uint16_t left;
    uint16_t top;
    uint16_t right;
    uint16_t bottom;
} cr3_area_t;

typedef struct cr3_slice {
    uint64_t offset;
    uint64_t size;
} cr3_slice_t;

typedef struct cr3_meta {
    uint16_t orientation;       /* default 1 (normal) */
    char model[64];             /* CMT1 tag 0x0110 */
    char datetime[24];          /* CMT2 tag 0x9003 DateTimeOriginal */
    uint32_t iso;               /* CMT2 tag 0x8827 ISO (0x8832 past 65535); 0 = unknown */
    uint8_t has_sensor_info;    /* CMT3 tag 0x00E0 */
    cr3_area_t sensor_crop;
    uint16_t sensor_ob_left;
    uint16_t sensor_ob_right;
    uint8_t has_wb;             /* CMT3 tag 0x4001 AsShot RGGB */
    uint16_t wb_rggb[4];
    uint8_t has_black;          /* CMT3 tag 0x4001 ChannelBlackLevel RGGB */
    uint16_t black_rggb[4];
    uint8_t has_white;          /* CMT3 tag 0x4001 Normal/SpecularWhiteLevel */
    uint16_t normal_white;
    uint16_t specular_white;
    uint16_t color_data_subver;
} cr3_meta_t;

/* Parsed Canon CMP1 box (85 bytes max in CR3 CRAW track). */
typedef struct cr3_cmp1 {
    uint16_t version;
    uint32_t f_width;
    uint32_t f_height;
    uint32_t tile_width;
    uint32_t tile_height;
    uint8_t n_bits;
    uint8_t n_planes;
    uint8_t cfa_layout;
    uint8_t enc_type;
    uint8_t image_levels;
    uint8_t has_tile_cols;
    uint8_t has_tile_rows;
    uint32_t mdat_hdr_size;
    uint8_t median_bits;
} cr3_cmp1_t;

typedef struct cr3_info {
    cr3_cmp1_t cmp1;
    uint64_t raw_offset;        /* first sample/chunk offset into mdat */
    uint64_t raw_size;          /* byte length of selected CRAW RAW frame */
    cr3_area_t recommended_area;
    cr3_area_t left_ob;
    cr3_area_t upper_ob;
    cr3_area_t active_area;
    cr3_slice_t cmt1;           /* TIFF IFD0 */
    cr3_slice_t cmt2;           /* Exif IFD */
    cr3_slice_t cmt3;           /* Canon MakerNotes */
    cr3_slice_t ctmd;           /* CTMD metadata track (MakerNotes/ColorData in CR3) */
    cr3_meta_t meta;            /* parsed CMT1/CMT2/CMT3/CTMD metadata */
    uint8_t has_cmp1;
    uint8_t has_cdi1;
} cr3_info_t;

/* Row delivery callback for streaming CRX level-0 decoding. */
typedef int (*cr3_row_cb_t)(void *ctx, uint32_t row, const uint16_t *bayer_row, uint32_t width);

/*
 * Parse the ISOBMFF container of a Canon .CR3 stream and locate the Lossless
 * RAW track (n_planes == 4). Rejects C-RAW (image_levels > 0) with
 * CR3_ERR_UNSUPPORTED_CRAW. Also parses CMT1/CMT2/CMT3 metadata when present.
 */
cr3_err_t cr3_parse_header(const cr3_io_t *io, cr3_info_t *out_info);

/*
 * Parse CMT1/CMT2/CMT3 TIFF/Exif/MakerNotes slices already located in info.
 */
cr3_err_t cr3_parse_metadata(const cr3_io_t *io, cr3_info_t *info);

/*
 * Resumable tile-row streaming decoder handle (for decoding in small steps).
 */
typedef struct cr3_decoder cr3_decoder_t;

/*
 * Open a resumable Lossless CR3 decoder handle. Copies *io and *alloc by value.
 */
cr3_err_t cr3_decoder_open(const cr3_io_t *io, const cr3_alloc_t *alloc,
                           const cr3_info_t *info, cr3_decoder_t **out_dec);

/*
 * Decode up to max_plane_rows plane rows (2 * max_plane_rows Bayer rows), or all
 * remaining rows when max_plane_rows == 0. Sets *out_done to 1 when complete.
 */
cr3_err_t cr3_decoder_step(cr3_decoder_t *dec, uint32_t max_plane_rows,
                           cr3_row_cb_t on_row, void *row_ctx, int *out_done);

/*
 * Close decoder handle and release all buffers via its allocator.
 */
void cr3_decoder_close(cr3_decoder_t *dec);

/*
 * Decode a Lossless CR3 frame (CMP1.image_levels == 0) tile-row by tile-row,
 * invoking on_row for each decoded 14-bit Bayer row.
 */
cr3_err_t cr3_decode_lossless(const cr3_io_t *io, const cr3_alloc_t *alloc,
                              const cr3_info_t *info, cr3_row_cb_t on_row, void *row_ctx);

#ifdef __cplusplus
}
#endif

#endif /* CR3_LOSSLESS_H */
