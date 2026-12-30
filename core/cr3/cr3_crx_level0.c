/* SPDX-License-Identifier: GPL-2.0-or-later */
/*
 * cr3_crx_level0.c - Standalone freestanding C99 Lossless CRX (image_levels == 0)
 * tile-row streaming decoder for Canon .CR3 files.
 *
 * Implements only lossless level-0 CRX (Golomb-Rice + MED/run-length) for
 * 4-plane Bayer RAW (enc_type 0 or 3, n_bits 9..14). Rejects C-RAW (levels > 0)
 * with CR3_ERR_UNSUPPORTED_CRAW.
 *
 * Algorithm and bitstream format derived from LibRaw src/decoders/crx.cpp
 * (Copyright (C) 2018-2019 Alexey Danilchenko / LibRaw LLC, dual-licensed
 * under LGPL-2.1 and CDDL-1.0; translated here and distributed under
 * GPL-2.0-or-later, as section 3 of the LGPL allows).
 */

#include "cr3_lossless.h"
#include <string.h>

#ifndef CRX_BS_BUF_SIZE
#define CRX_BS_BUF_SIZE 4096u
#endif

static uint16_t be16(const uint8_t *p)
{
    return (uint16_t)(((uint16_t)p[0] << 8) | (uint16_t)p[1]);
}

static uint32_t be24(const uint8_t *p)
{
    return ((uint32_t)p[0] << 16) | ((uint32_t)p[1] << 8) | (uint32_t)p[2];
}

static uint32_t be32(const uint8_t *p)
{
    return ((uint32_t)p[0] << 24) |
           ((uint32_t)p[1] << 16) |
           ((uint32_t)p[2] << 8)  |
           (uint32_t)p[3];
}

static int32_t add_i32(int32_t a, int32_t b)
{
    return (int32_t)((uint32_t)a + (uint32_t)b);
}

static int32_t sub_i32(int32_t a, int32_t b)
{
    return (int32_t)((uint32_t)a - (uint32_t)b);
}

static uint32_t abs_u32(int32_t x)
{
    return x < 0 ? (0u - (uint32_t)x) : (uint32_t)x;
}

static uint64_t abs_u64(int64_t x)
{
    return x < 0 ? (0ULL - (uint64_t)x) : (uint64_t)x;
}

static int64_t asr64(int64_t v, int shift)
{
    if (v >= 0)
        return (int64_t)((uint64_t)v >> shift);
    return -(int64_t)((((uint64_t)0 - (uint64_t)v) + ((1ULL << shift) - 1ULL)) >> shift);
}

static uint16_t clamp_u16_i64(int64_t v, int32_t lo, int32_t hi)
{
    if (v < (int64_t)lo) return (uint16_t)lo;
    if (v > (int64_t)hi) return (uint16_t)hi;
    return (uint16_t)v;
}

/* UB-free zigzag unsigned -> signed error conversion. */
static int32_t zigzag_to_i32(uint32_t code)
{
    uint32_t u = (code >> 1) ^ (0u - (code & 1u));
    return (int32_t)u;
}

static uint32_t clz32(uint32_t x)
{
#if defined(__GNUC__)
    /* single CLZ instruction on ARMv5+/x86; callers never pass 0 except via the
     * explicit fallback below */
    if (x != 0u)
        return (uint32_t)__builtin_clz(x);
    return 32u;
#else
    uint32_t n = 0;
    if ((x & 0xFFFF0000u) == 0u) { n += 16u; x <<= 16; }
    if ((x & 0xFF000000u) == 0u) { n += 8u;  x <<= 8;  }
    if ((x & 0xF0000000u) == 0u) { n += 4u;  x <<= 4;  }
    if ((x & 0xC0000000u) == 0u) { n += 2u;  x <<= 2;  }
    if ((x & 0x80000000u) == 0u) { n += 1u; }
    return n;
#endif
}

static const uint32_t CRX_JS[32] = {
    1, 1, 1, 1, 2, 2, 2, 2,
    4, 4, 4, 4, 8, 8, 8, 8,
    0x10, 0x10, 0x20, 0x20, 0x40, 0x40, 0x80, 0x80,
    0x100, 0x200, 0x400, 0x800, 0x1000, 0x2000, 0x4000, 0x8000
};

static const uint32_t CRX_J[32] = {
    0, 0, 0, 0, 1, 1, 1, 1,
    2, 2, 2, 2, 3, 3, 3, 3,
    4, 4, 5, 5, 6, 6, 7, 7,
    8, 9, 10, 11, 12, 13, 14, 15
};

typedef struct crx_bs {
    const cr3_io_t *io;
    uint64_t cur_offset;
    uint64_t rem_size;
    uint32_t cur_pos;
    uint32_t cur_buf_size;
    uint32_t bit_data;
    int32_t bits_left;
    int err;
    uint8_t buf[CRX_BS_BUF_SIZE];
} crx_bs_t;

static void bs_fill(crx_bs_t *bs)
{
    if (bs->err || bs->cur_pos < bs->cur_buf_size || bs->rem_size == 0)
        return;

    bs->cur_pos = 0;
    bs->cur_buf_size = 0;

    size_t want = bs->rem_size < CRX_BS_BUF_SIZE ? (size_t)bs->rem_size : (size_t)CRX_BS_BUF_SIZE;
    if (bs->io->seek(bs->io->ctx, bs->cur_offset) != 0) {
        bs->err = 1;
        return;
    }
    size_t got = 0;
    if (bs->io->read(bs->io->ctx, bs->buf, want, &got) != 0 || got == 0) {
        bs->err = 1;
        return;
    }
    bs->cur_buf_size = (uint32_t)got;
    bs->cur_offset += got;
    bs->rem_size -= got;
}

static void bs_init(crx_bs_t *bs, const cr3_io_t *io, uint64_t offset, uint64_t size)
{
    bs->io = io;
    bs->cur_offset = offset;
    bs->rem_size = size;
    bs->cur_pos = 0;
    bs->cur_buf_size = 0;
    bs->bit_data = 0;
    bs->bits_left = 0;
    bs->err = 0;
    bs_fill(bs);
}

static uint32_t bs_get_zeros(crx_bs_t *bs)
{
    if (bs->err)
        return 0;

    if (bs->bit_data != 0u) {
        uint32_t z = clz32(bs->bit_data);
        uint32_t consume = z + 1u;
        bs->bit_data = (consume >= 32u) ? 0u : (bs->bit_data << consume);
        bs->bits_left -= (int32_t)consume;
        return z;
    }

    uint32_t total_zeros = (uint32_t)bs->bits_left;
    while (!bs->err) {
        while (bs->cur_pos + 4u <= bs->cur_buf_size) {
            uint32_t w = be32(bs->buf + bs->cur_pos);
            bs->cur_pos += 4u;
            bs_fill(bs);
            if (w != 0u) {
                uint32_t z = clz32(w);
                uint32_t consume = z + 1u;
                bs->bit_data = (consume >= 32u) ? 0u : (w << consume);
                bs->bits_left = 32 - (int32_t)consume;
                return total_zeros + z;
            }
            total_zeros += 32u;
        }
        if (bs->cur_pos >= bs->cur_buf_size) {
            bs_fill(bs);
            if (bs->cur_pos >= bs->cur_buf_size) {
                bs->err = 1;
                return total_zeros;
            }
        }
        uint8_t b = bs->buf[bs->cur_pos++];
        bs_fill(bs);
        if (b != 0u) {
            uint32_t w = (uint32_t)b << 24;
            uint32_t z = clz32(w);
            uint32_t consume = z + 1u;
            bs->bit_data = (consume >= 32u) ? 0u : (w << consume);
            bs->bits_left = 8 - (int32_t)consume;
            return total_zeros + z;
        }
        total_zeros += 8u;
    }
    return total_zeros;
}

static uint32_t bs_get_bits(crx_bs_t *bs, int bits)
{
    if (bits <= 0 || bs->err)
        return 0;

    int32_t bits_left = bs->bits_left;
    uint32_t bit_data = bs->bit_data;

    if (bits_left < bits) {
        if (bs->cur_pos + 4u <= bs->cur_buf_size) {
            uint32_t next_word = be32(bs->buf + bs->cur_pos);
            bs->cur_pos += 4u;
            bs_fill(bs);
            int32_t need = bits - bits_left;
            uint32_t combined = (bits_left > 0 ? (next_word >> bits_left) : next_word) | bit_data;
            uint32_t result = combined >> (32 - bits);
            bs->bit_data = (need >= 32) ? 0u : (next_word << need);
            bs->bits_left = 32 - need;
            return result;
        }
        do {
            if (bs->cur_pos >= bs->cur_buf_size) {
                bs_fill(bs);
                if (bs->cur_pos >= bs->cur_buf_size) {
                    bs->err = 1;
                    return 0;
                }
            }
            bits_left += 8;
            uint8_t b = bs->buf[bs->cur_pos++];
            bs_fill(bs);
            bit_data |= (uint32_t)b << (32 - bits_left);
        } while (bits_left < bits);
    }

    uint32_t result = bit_data >> (32 - bits);
    bs->bit_data = (bits >= 32) ? 0u : (bit_data << bits);
    bs->bits_left = bits_left - bits;
    return result;
}

static int32_t predict_k_param(int32_t prev_k, uint32_t bit_code, int32_t max_val)
{
    int32_t k = prev_k;
    if (k < 0) k = 0;
    if (k > 31) k = 31;
    int32_t new_k = k - (bit_code < (1u << k >> 1) ? 1 : 0) +
                    ((bit_code >> k) > 2u ? 1 : 0) +
                    ((bit_code >> k) > 5u ? 1 : 0);
    if (new_k < 0) new_k = 0;
    if (max_val > 0 && new_k > max_val)
        return max_val;
    if (new_k > 31)
        return 31;
    return new_k;
}

typedef struct crx_band_param {
    crx_bs_t bs;
    int32_t width;
    int32_t height;
    int32_t cur_line;
    int32_t s_param;
    int32_t k_param;
    int32_t rounded_bits_mask;
    int32_t rounded_bits;
    int32_t supports_partial;
    int32_t empty;
    int32_t *param_data;    /* 2 * (width + 2) */
    int32_t *non_progr_data;/* width if !supports_partial */
    int32_t *line0;
    int32_t *line1;
    int32_t *line2;
} crx_band_param_t;

static void decode_symbol_l1(crx_band_param_t *p, int do_med, int not_eol)
{
    if (do_med) {
        int32_t symb[4];
        int32_t delta = sub_i32(p->line0[1], p->line0[0]);
        symb[2] = p->line1[0];
        symb[0] = symb[1] = add_i32(delta, symb[2]);
        symb[3] = p->line0[1];

        int idx = (((p->line0[0] < p->line1[0]) ^ (delta < 0)) << 1) +
                  ((p->line1[0] < p->line0[1]) ^ (delta < 0));
        p->line1[1] = symb[idx];
    } else {
        p->line1[1] = p->line0[1];
    }

    uint32_t code = bs_get_zeros(&p->bs);
    if (code >= 41u)
        code = bs_get_bits(&p->bs, 21);
    else if (p->k_param > 0)
        code = bs_get_bits(&p->bs, p->k_param) | (code << p->k_param);

    p->line1[1] = add_i32(p->line1[1], zigzag_to_i32(code));

    if (not_eol) {
        uint64_t next_delta_u = (uint64_t)abs_u32(sub_i32(p->line0[2], p->line0[1])) * 2ULL;
        code = (uint32_t)(((uint64_t)code + next_delta_u) >> 1);
        ++p->line0;
    }

    p->k_param = predict_k_param(p->k_param, code, 15);
    ++p->line1;
}

static int decode_line_med(crx_band_param_t *p)
{
    int32_t length = p->width;
    p->line1[0] = p->line0[1];

    for (; length > 1; --length) {
        if (p->line1[0] != p->line0[1] || p->line1[0] != p->line0[2]) {
            decode_symbol_l1(p, 1, 1);
        } else {
            int32_t n_syms = 0;
            if (bs_get_bits(&p->bs, 1)) {
                n_syms = 1;
                while (bs_get_bits(&p->bs, 1)) {
                    n_syms += (int32_t)CRX_JS[p->s_param];
                    if (n_syms > length) {
                        n_syms = length;
                        break;
                    }
                    if (p->s_param < 31)
                        ++p->s_param;
                    if (n_syms == length)
                        break;
                }
                if (n_syms < length) {
                    if (CRX_J[p->s_param])
                        n_syms += (int32_t)bs_get_bits(&p->bs, (int)CRX_J[p->s_param]);
                    if (p->s_param > 0)
                        --p->s_param;
                    if (n_syms > length)
                        return -1;
                }
                length -= n_syms;
                p->line0 += n_syms;
                while (n_syms-- > 0) {
                    p->line1[1] = p->line1[0];
                    ++p->line1;
                }
            }
            if (length > 0)
                decode_symbol_l1(p, 0, length > 1);
        }
    }

    if (length == 1)
        decode_symbol_l1(p, 1, 0);

    p->line1[1] = add_i32(p->line1[0], 1);
    return p->bs.err ? -1 : 0;
}

static void decode_symbol_l1_rounded(crx_band_param_t *p, int do_sym, int do_code)
{
    int32_t sym = p->line0[1];
    if (do_sym) {
        int32_t symb[4];
        int32_t delta_h = sub_i32(p->line0[1], p->line0[0]);
        symb[2] = p->line1[0];
        symb[0] = symb[1] = add_i32(delta_h, symb[2]);
        symb[3] = p->line0[1];
        int idx = (((p->line0[0] < p->line1[0]) ^ (delta_h < 0)) << 1) +
                  ((p->line1[0] < p->line0[1]) ^ (delta_h < 0));
        sym = symb[idx];
    }

    uint32_t bit_code = bs_get_zeros(&p->bs);
    if (bit_code >= 41u)
        bit_code = bs_get_bits(&p->bs, 21);
    else if (p->k_param > 0)
        bit_code = bs_get_bits(&p->bs, p->k_param) | (bit_code << p->k_param);

    int32_t code = zigzag_to_i32(bit_code);
    int32_t sign_adj = code < 0 ? -1 : 0;
    int32_t step = (int32_t)((uint32_t)p->rounded_bits_mask * 2u * (uint32_t)code);
    p->line1[1] = add_i32(add_i32(step, sign_adj), sym);

    if (do_code) {
        int64_t l01 = p->line0[1];
        int64_t l02 = p->line0[2];
        int64_t rmask = p->rounded_bits_mask;
        uint64_t abs_d;
        if (l02 > l01)
            abs_d = (uint64_t)((l02 - l01 + rmask - 1) >> p->rounded_bits);
        else
            abs_d = (uint64_t)((l01 - l02 + rmask) >> p->rounded_bits);
        p->k_param = predict_k_param(p->k_param, (uint32_t)(((uint64_t)bit_code + 2ULL * abs_d) >> 1), 15);
    } else {
        p->k_param = predict_k_param(p->k_param, bit_code, 15);
    }
    ++p->line1;
}

static int decode_line_rounded(crx_band_param_t *p)
{
    int32_t value_reached = 0;
    p->line0[0] = p->line0[1];
    p->line1[0] = p->line0[1];
    int32_t length = p->width;

    for (; length > 1; --length) {
        if (abs_u32(sub_i32(p->line0[2], p->line0[1])) > (uint32_t)p->rounded_bits_mask) {
            decode_symbol_l1_rounded(p, 1, 1);
            ++p->line0;
            value_reached = 1;
        } else if (value_reached || abs_u32(sub_i32(p->line0[0], p->line1[0])) > (uint32_t)p->rounded_bits_mask) {
            decode_symbol_l1_rounded(p, 1, 1);
            ++p->line0;
            value_reached = 0;
        } else {
            int32_t n_syms = 0;
            if (bs_get_bits(&p->bs, 1)) {
                n_syms = 1;
                while (bs_get_bits(&p->bs, 1)) {
                    n_syms += (int32_t)CRX_JS[p->s_param];
                    if (n_syms > length) {
                        n_syms = length;
                        break;
                    }
                    if (p->s_param < 31)
                        ++p->s_param;
                    if (n_syms == length)
                        break;
                }
                if (n_syms < length) {
                    if (CRX_J[p->s_param])
                        n_syms += (int32_t)bs_get_bits(&p->bs, (int)CRX_J[p->s_param]);
                    if (p->s_param > 0)
                        --p->s_param;
                }
                if (n_syms > length)
                    return -1;
            }
            length -= n_syms;
            p->line0 += n_syms;
            while (n_syms-- > 0) {
                p->line1[1] = p->line1[0];
                ++p->line1;
            }
            if (length > 1) {
                decode_symbol_l1_rounded(p, 0, 1);
                ++p->line0;
                value_reached = abs_u32(sub_i32(p->line0[1], p->line0[0])) > (uint32_t)p->rounded_bits_mask;
            } else if (length == 1) {
                decode_symbol_l1_rounded(p, 0, 0);
            }
        }
    }

    if (length == 1)
        decode_symbol_l1_rounded(p, 1, 0);

    p->line1[1] = add_i32(p->line1[0], 1);
    return p->bs.err ? -1 : 0;
}

static int decode_line_noref(crx_band_param_t *p)
{
    int32_t i = 0;
    for (; i < p->width - 1; i++) {
        if ((p->line0[i + 2] | p->line0[i + 1] | p->line1[i]) != 0) {
            uint32_t code = bs_get_zeros(&p->bs);
            if (code >= 41u)
                code = bs_get_bits(&p->bs, 21);
            else if (p->k_param > 0)
                code = bs_get_bits(&p->bs, p->k_param) | (code << p->k_param);
            p->line1[i + 1] = zigzag_to_i32(code);
            p->k_param = predict_k_param(p->k_param, code, 0);
            if (p->line2[i + 1] - p->k_param <= 1) {
                if (p->k_param >= 15)
                    p->k_param = 15;
            } else {
                ++p->k_param;
            }
        } else {
            int32_t n_syms = 0;
            if (bs_get_bits(&p->bs, 1)) {
                n_syms = 1;
                if (i != p->width - 1) {
                    while (bs_get_bits(&p->bs, 1)) {
                        n_syms += (int32_t)CRX_JS[p->s_param];
                        if (i + n_syms > p->width) {
                            n_syms = p->width - i;
                            break;
                        }
                        if (p->s_param < 31)
                            ++p->s_param;
                        if (i + n_syms == p->width)
                            break;
                    }
                    if (i + n_syms < p->width) {
                        if (CRX_J[p->s_param])
                            n_syms += (int32_t)bs_get_bits(&p->bs, (int)CRX_J[p->s_param]);
                        if (p->s_param > 0)
                            --p->s_param;
                    }
                    if (i + n_syms > p->width)
                        return -1;
                }
            }
            if (n_syms > 0) {
                memset(p->line1 + i + 1, 0, (size_t)n_syms * sizeof(int32_t));
                memset(p->line2 + i, 0, (size_t)n_syms * sizeof(int32_t));
                i += n_syms;
            }
            if (i >= p->width - 1) {
                if (i == p->width - 1) {
                    uint32_t code = bs_get_zeros(&p->bs);
                    if (code >= 41u)
                        code = bs_get_bits(&p->bs, 21);
                    else if (p->k_param > 0)
                        code = bs_get_bits(&p->bs, p->k_param) | (code << p->k_param);
                    p->line1[i + 1] = zigzag_to_i32(code + 1u);
                    p->k_param = predict_k_param(p->k_param, code, 15);
                    p->line2[i] = p->k_param;
                }
                continue;
            } else {
                uint32_t code = bs_get_zeros(&p->bs);
                if (code >= 41u)
                    code = bs_get_bits(&p->bs, 21);
                else if (p->k_param > 0)
                    code = bs_get_bits(&p->bs, p->k_param) | (code << p->k_param);
                p->line1[i + 1] = zigzag_to_i32(code + 1u);
                p->k_param = predict_k_param(p->k_param, code, 0);
                if (p->line2[i + 1] - p->k_param <= 1) {
                    if (p->k_param >= 15)
                        p->k_param = 15;
                } else {
                    ++p->k_param;
                }
            }
        }
        p->line2[i] = p->k_param;
    }

    if (i == p->width - 1) {
        uint32_t code = bs_get_zeros(&p->bs);
        if (code >= 41u)
            code = bs_get_bits(&p->bs, 21);
        else if (p->k_param > 0)
            code = bs_get_bits(&p->bs, p->k_param) | (code << p->k_param);
        p->line1[i + 1] = zigzag_to_i32(code);
        p->k_param = predict_k_param(p->k_param, code, 15);
        p->line2[i] = p->k_param;
    }

    return p->bs.err ? -1 : 0;
}

static int decode_top_line(crx_band_param_t *p)
{
    p->line1[0] = 0;
    int32_t length = p->width;

    for (; length > 1; --length) {
        if (p->line1[0]) {
            p->line1[1] = p->line1[0];
        } else {
            int32_t n_syms = 0;
            if (bs_get_bits(&p->bs, 1)) {
                n_syms = 1;
                while (bs_get_bits(&p->bs, 1)) {
                    n_syms += (int32_t)CRX_JS[p->s_param];
                    if (n_syms > length) {
                        n_syms = length;
                        break;
                    }
                    if (p->s_param < 31)
                        ++p->s_param;
                    if (n_syms == length)
                        break;
                }
                if (n_syms < length) {
                    if (CRX_J[p->s_param])
                        n_syms += (int32_t)bs_get_bits(&p->bs, (int)CRX_J[p->s_param]);
                    if (p->s_param > 0)
                        --p->s_param;
                    if (n_syms > length)
                        return -1;
                }
                length -= n_syms;
                while (n_syms-- > 0) {
                    p->line1[1] = p->line1[0];
                    ++p->line1;
                }
                if (length <= 0)
                    break;
            }
            p->line1[1] = 0;
        }

        uint32_t code = bs_get_zeros(&p->bs);
        if (code >= 41u)
            code = bs_get_bits(&p->bs, 21);
        else if (p->k_param > 0)
            code = bs_get_bits(&p->bs, p->k_param) | (code << p->k_param);
        p->line1[1] = add_i32(p->line1[1], zigzag_to_i32(code));
        p->k_param = predict_k_param(p->k_param, code, 15);
        ++p->line1;
    }

    if (length == 1) {
        p->line1[1] = p->line1[0];
        uint32_t code = bs_get_zeros(&p->bs);
        if (code >= 41u)
            code = bs_get_bits(&p->bs, 21);
        else if (p->k_param > 0)
            code = bs_get_bits(&p->bs, p->k_param) | (code << p->k_param);
        p->line1[1] = add_i32(p->line1[1], zigzag_to_i32(code));
        p->k_param = predict_k_param(p->k_param, code, 15);
        ++p->line1;
    }

    p->line1[1] = add_i32(p->line1[0], 1);
    return p->bs.err ? -1 : 0;
}

static int decode_top_line_rounded(crx_band_param_t *p)
{
    p->line1[0] = 0;
    int32_t length = p->width;

    for (; length > 1; --length) {
        if (abs_u32(p->line1[0]) > (uint32_t)p->rounded_bits_mask) {
            p->line1[1] = p->line1[0];
        } else {
            int32_t n_syms = 0;
            if (bs_get_bits(&p->bs, 1)) {
                n_syms = 1;
                while (bs_get_bits(&p->bs, 1)) {
                    n_syms += (int32_t)CRX_JS[p->s_param];
                    if (n_syms > length) {
                        n_syms = length;
                        break;
                    }
                    if (p->s_param < 31)
                        ++p->s_param;
                    if (n_syms == length)
                        break;
                }
                if (n_syms < length) {
                    if (CRX_J[p->s_param])
                        n_syms += (int32_t)bs_get_bits(&p->bs, (int)CRX_J[p->s_param]);
                    if (p->s_param > 0)
                        --p->s_param;
                    if (n_syms > length)
                        return -1;
                }
            }
            length -= n_syms;
            while (n_syms-- > 0) {
                p->line1[1] = p->line1[0];
                ++p->line1;
            }
            if (length <= 0)
                break;
            p->line1[1] = 0;
        }

        uint32_t code = bs_get_zeros(&p->bs);
        if (code >= 41u)
            code = bs_get_bits(&p->bs, 21);
        else if (p->k_param > 0)
            code = bs_get_bits(&p->bs, p->k_param) | (code << p->k_param);
        int32_t s_val = zigzag_to_i32(code);
        int32_t sign_adj = s_val < 0 ? -1 : 0;
        int32_t step = (int32_t)((uint32_t)p->rounded_bits_mask * 2u * (uint32_t)s_val);
        p->line1[1] = add_i32(p->line1[1], add_i32(step, sign_adj));
        p->k_param = predict_k_param(p->k_param, code, 15);
        ++p->line1;
    }

    if (length == 1) {
        uint32_t code = bs_get_zeros(&p->bs);
        if (code >= 41u)
            code = bs_get_bits(&p->bs, 21);
        else if (p->k_param > 0)
            code = bs_get_bits(&p->bs, p->k_param) | (code << p->k_param);
        int32_t s_val = zigzag_to_i32(code);
        int32_t sign_adj = s_val < 0 ? -1 : 0;
        int32_t step = (int32_t)((uint32_t)p->rounded_bits_mask * 2u * (uint32_t)s_val);
        p->line1[1] = add_i32(p->line1[1], add_i32(step, sign_adj));
        p->k_param = predict_k_param(p->k_param, code, 15);
        ++p->line1;
    }

    p->line1[1] = add_i32(p->line1[0], 1);
    return p->bs.err ? -1 : 0;
}

static int decode_top_line_noref(crx_band_param_t *p)
{
    p->line0[0] = 0;
    p->line1[0] = 0;
    int32_t length = p->width;

    for (; length > 1; --length) {
        if (p->line1[0]) {
            uint32_t code = bs_get_zeros(&p->bs);
            if (code >= 41u)
                code = bs_get_bits(&p->bs, 21);
            else if (p->k_param > 0)
                code = bs_get_bits(&p->bs, p->k_param) | (code << p->k_param);
            p->line1[1] = zigzag_to_i32(code);
            p->k_param = predict_k_param(p->k_param, code, 15);
        } else {
            int32_t n_syms = 0;
            if (bs_get_bits(&p->bs, 1)) {
                n_syms = 1;
                while (bs_get_bits(&p->bs, 1)) {
                    n_syms += (int32_t)CRX_JS[p->s_param];
                    if (n_syms > length) {
                        n_syms = length;
                        break;
                    }
                    if (p->s_param < 31)
                        ++p->s_param;
                    if (n_syms == length)
                        break;
                }
                if (n_syms < length) {
                    if (CRX_J[p->s_param])
                        n_syms += (int32_t)bs_get_bits(&p->bs, (int)CRX_J[p->s_param]);
                    if (p->s_param > 0)
                        --p->s_param;
                    if (n_syms > length)
                        return -1;
                }
            }
            length -= n_syms;
            while (n_syms-- > 0) {
                p->line2[0] = 0;
                p->line1[1] = 0;
                ++p->line1;
                ++p->line2;
            }
            if (length <= 0)
                break;

            uint32_t code = bs_get_zeros(&p->bs);
            if (code >= 41u)
                code = bs_get_bits(&p->bs, 21);
            else if (p->k_param > 0)
                code = bs_get_bits(&p->bs, p->k_param) | (code << p->k_param);
            p->line1[1] = zigzag_to_i32(code + 1u);
            p->k_param = predict_k_param(p->k_param, code, 15);
        }
        p->line2[0] = p->k_param;
        ++p->line2;
        ++p->line1;
    }

    if (length == 1) {
        uint32_t code = bs_get_zeros(&p->bs);
        if (code >= 41u)
            code = bs_get_bits(&p->bs, 21);
        else if (p->k_param > 0)
            code = bs_get_bits(&p->bs, p->k_param) | (code << p->k_param);
        p->line1[1] = zigzag_to_i32(code);
        p->k_param = predict_k_param(p->k_param, code, 15);
        p->line2[0] = p->k_param;
        ++p->line1;
    }

    p->line1[1] = 0;
    return p->bs.err ? -1 : 0;
}

static int decode_band_line(crx_band_param_t *p, int32_t *out_line)
{
    if (p->cur_line >= p->height)
        return -1;

    if (p->empty) {
        memset(out_line, 0, (size_t)p->width * sizeof(int32_t));
        ++p->cur_line;
        return 0;
    }

    int32_t line_len = p->width + 2;
    int rc;

    if (p->cur_line == 0) {
        p->s_param = 0;
        p->k_param = 0;
        p->line0 = p->param_data;
        p->line1 = p->line0 + line_len;
        int32_t *dst = p->line1 + 1;

        if (p->supports_partial) {
            if (p->rounded_bits_mask <= 0) {
                rc = decode_top_line(p);
            } else {
                p->rounded_bits = 1;
                if (p->rounded_bits_mask & ~1) {
                    while (p->rounded_bits_mask >> p->rounded_bits)
                        ++p->rounded_bits;
                }
                rc = decode_top_line_rounded(p);
            }
        } else {
            p->line2 = p->non_progr_data;
            rc = decode_top_line_noref(p);
        }
        if (rc != 0)
            return rc;
        memcpy(out_line, dst, (size_t)p->width * sizeof(int32_t));
        ++p->cur_line;
        return 0;
    }

    if (p->cur_line & 1) {
        p->line1 = p->param_data;
        p->line0 = p->line1 + line_len;
    } else {
        p->line0 = p->param_data;
        p->line1 = p->line0 + line_len;
    }
    int32_t *dst = p->line1 + 1;

    if (!p->supports_partial) {
        p->line2 = p->non_progr_data;
        rc = decode_line_noref(p);
    } else if (p->rounded_bits_mask <= 0) {
        rc = decode_line_med(p);
    } else {
        rc = decode_line_rounded(p);
    }
    if (rc != 0)
        return rc;

    memcpy(out_line, dst, (size_t)p->width * sizeof(int32_t));
    ++p->cur_line;
    return 0;
}

typedef struct crx_tile_comp_desc {
    uint64_t subband_mdat_offset;
    uint32_t subband_data_size;
    int32_t rounded_bits_mask;
    uint8_t supports_partial;
} crx_tile_comp_desc_t;

typedef struct crx_tile_desc {
    uint16_t width;
    uint16_t height;
    crx_tile_comp_desc_t comps[4];
} crx_tile_desc_t;

static cr3_err_t parse_mdat_headers(const cr3_cmp1_t *cmp1, const uint8_t *hdr_buf, size_t hdr_len,
                                    uint64_t base_mdat_offset, uint32_t plane_w, uint32_t plane_h,
                                    uint32_t tile_pw, uint32_t tile_ph,
                                    uint32_t tile_cols, uint32_t tile_rows,
                                    crx_tile_desc_t *tiles)
{
    uint32_t n_tiles = tile_cols * tile_rows;
    const uint8_t *ptr = hdr_buf;
    size_t rem = hdr_len;
    uint64_t tile_offset = 0;

    for (uint32_t t = 0; t < n_tiles; t++) {
        uint32_t t_row = t / tile_cols;
        uint32_t t_col = t % tile_cols;
        tiles[t].width  = (uint16_t)((t_col + 1u < tile_cols) ? tile_pw : (plane_w - tile_pw * (tile_cols - 1u)));
        tiles[t].height = (uint16_t)((t_row + 1u < tile_rows) ? tile_ph : (plane_h - tile_ph * (tile_rows - 1u)));

        if (rem < 4)
            return CR3_ERR_FORMAT;

        uint16_t hdr_sign = be16(ptr);
        uint16_t hdr_size = be16(ptr + 2);
        if ((hdr_sign != 0xFF01u || hdr_size != 8u) &&
            (hdr_sign != 0xFF11u || (hdr_size != 8u && hdr_size != 16u)))
            return CR3_ERR_FORMAT;
        if (rem < (size_t)hdr_size + 4u)
            return CR3_ERR_FORMAT;
        if (be16(ptr + 8) != t)
            return CR3_ERR_FORMAT;
        uint16_t tail_sign = be16(ptr + 10);
        if ((hdr_size == 8u && tail_sign != 0u) || (hdr_size == 16u && tail_sign != 0x4000u))
            return CR3_ERR_FORMAT;

        uint32_t tile_size = be32(ptr + 4);
        uint32_t qp_size = 0;
        uint16_t extra_size = 0;
        if (hdr_size == 16u) {
            if (be16(ptr + 18) != 0u)
                return CR3_ERR_FORMAT;
            qp_size = be32(ptr + 12);
            extra_size = be16(ptr + 16);
        }

        ptr += hdr_size + 4u;
        rem -= (size_t)hdr_size + 4u;

        uint64_t comp_offset = 0;
        for (uint32_t p = 0; p < 4u; p++) {
            if (rem < 12u)
                return CR3_ERR_FORMAT;
            uint16_t c_sign = be16(ptr);
            uint16_t c_size_hdr = be16(ptr + 2);
            if ((c_sign != 0xFF02u && c_sign != 0xFF12u) || c_size_hdr != 8u)
                return CR3_ERR_FORMAT;
            if ((uint32_t)(ptr[8] >> 4) != p)
                return CR3_ERR_FORMAT;
            if (be24(ptr + 9) != 0u)
                return CR3_ERR_FORMAT;

            uint32_t comp_size = be32(ptr + 4);
            uint8_t comp_rounded_bits = (uint8_t)((ptr[8] >> 1) & 3u);
            uint8_t supports_partial = (uint8_t)((ptr[8] & 8u) != 0u);

            if (comp_rounded_bits && !supports_partial)
                return CR3_ERR_FORMAT;

            tiles[t].comps[p].supports_partial = supports_partial;
            tiles[t].comps[p].rounded_bits_mask = comp_rounded_bits ? (1 << (comp_rounded_bits - 1)) : 0;

            ptr += 12u;
            rem -= 12u;

            /* Subband header (levels == 0 -> exactly 1 subband, index 0) */
            if (rem < 4u)
                return CR3_ERR_FORMAT;
            uint16_t b_sign = be16(ptr);
            uint16_t b_hdr_sz = be16(ptr + 2);
            if (rem < (size_t)b_hdr_sz + 4u)
                return CR3_ERR_FORMAT;
            if ((b_sign != 0xFF03u || b_hdr_sz != 8u) &&
                (b_sign != 0xFF13u || b_hdr_sz != 16u))
                return CR3_ERR_FORMAT;
            if ((ptr[8] >> 4) != 0u)
                return CR3_ERR_FORMAT;

            uint32_t subband_size = be32(ptr + 4);
            uint32_t subband_data_size;
            if (b_sign == 0xFF03u) {
                uint32_t bit_data = be32(ptr + 8);
                uint32_t pad = bit_data & 0x7FFFFu;
                if (pad > subband_size)
                    return CR3_ERR_FORMAT;
                subband_data_size = subband_size - pad;
            } else {
                if (be16(ptr + 8) & 0x0FFFu)
                    return CR3_ERR_FORMAT;
                if (be16(ptr + 18) != 0u)
                    return CR3_ERR_FORMAT;
                uint32_t pad = be16(ptr + 16);
                if (pad > subband_size)
                    return CR3_ERR_FORMAT;
                subband_data_size = subband_size - pad;
            }

            tiles[t].comps[p].subband_data_size = subband_data_size;
            tiles[t].comps[p].subband_mdat_offset =
                base_mdat_offset + cmp1->mdat_hdr_size + tile_offset + qp_size + extra_size + comp_offset;

            comp_offset += comp_size;
            ptr += b_hdr_sz + 4u;
            rem -= (size_t)b_hdr_sz + 4u;
        }

        tile_offset += tile_size;
    }

    (void)cmp1;
    return CR3_OK;
}

static void convert_plane_row_to_bayer(const cr3_cmp1_t *cmp1, uint32_t plane_w,
                                       int32_t *const plane_lines[4],
                                       uint16_t *bayer_even, uint16_t *bayer_odd)
{
    uint16_t *out_tl;
    uint16_t *out_tr;
    uint16_t *out_bl;
    uint16_t *out_br;

    /* Map plane indices (0..3) to Bayer 2x2 cell matching crxSetupImageData. */
    switch (cmp1->cfa_layout) {
    case 0: /* R G / G B */
        out_tl = bayer_even;     out_tr = bayer_even + 1;
        out_bl = bayer_odd;      out_br = bayer_odd + 1;
        break;
    case 1: /* G R / B G */
        out_tr = bayer_even;     out_tl = bayer_even + 1;
        out_br = bayer_odd;      out_bl = bayer_odd + 1;
        break;
    case 2: /* G B / R G */
        out_bl = bayer_even;     out_br = bayer_even + 1;
        out_tl = bayer_odd;      out_tr = bayer_odd + 1;
        break;
    default: /* 3: B G / G R */
        out_br = bayer_even;     out_bl = bayer_even + 1;
        out_tr = bayer_odd;      out_tl = bayer_odd + 1;
        break;
    }

    if (cmp1->enc_type == 3) {
        int64_t median = (1LL << (cmp1->median_bits - 1)) * 1024LL;
        int32_t max_val = (1 << cmp1->median_bits) - 1;
        const int32_t *p0 = plane_lines[0];
        const int32_t *p1 = plane_lines[1];
        const int32_t *p2 = plane_lines[2];
        const int32_t *p3 = plane_lines[3];

        for (uint32_t i = 0; i < plane_w; i++) {
            int64_t v_p0 = p0[i];
            int64_t v_p1 = p1[i];
            int64_t v_p2 = p2[i];
            int64_t v_p3 = p3[i];

            int64_t gr_raw = median + v_p0 * 1024LL - 168LL * v_p1 - 585LL * v_p3;
            int64_t abs_gr = (int64_t)((abs_u64(gr_raw) + 512ULL) >> 9);
            int64_t gr_even = abs_gr & ~1LL;
            int64_t gr = (gr_raw < 0) ? -gr_even : gr_even;

            int64_t v0 = asr64(median + v_p0 * 1024LL + 1510LL * v_p3 + 512LL, 10);
            int64_t v1 = asr64(v_p2 + gr + 1LL, 1);
            int64_t v2 = asr64(gr - v_p2 + 1LL, 1);
            int64_t v3 = asr64(median + v_p0 * 1024LL + 1927LL * v_p1 + 512LL, 10);

            out_tl[2u * i] = clamp_u16_i64(v0, 0, max_val);
            out_tr[2u * i] = clamp_u16_i64(v1, 0, max_val);
            out_bl[2u * i] = clamp_u16_i64(v2, 0, max_val);
            out_br[2u * i] = clamp_u16_i64(v3, 0, max_val);
        }
    } else {
        int64_t median = 1LL << (cmp1->n_bits - 1);
        int32_t max_val = (1 << cmp1->n_bits) - 1;
        const int32_t *p0 = plane_lines[0];
        const int32_t *p1 = plane_lines[1];
        const int32_t *p2 = plane_lines[2];
        const int32_t *p3 = plane_lines[3];

        for (uint32_t i = 0; i < plane_w; i++) {
            out_tl[2u * i] = clamp_u16_i64(median + (int64_t)p0[i], 0, max_val);
            out_tr[2u * i] = clamp_u16_i64(median + (int64_t)p1[i], 0, max_val);
            out_bl[2u * i] = clamp_u16_i64(median + (int64_t)p2[i], 0, max_val);
            out_br[2u * i] = clamp_u16_i64(median + (int64_t)p3[i], 0, max_val);
        }
    }
}

struct cr3_decoder {
    cr3_io_t io;
    cr3_alloc_t alloc;
    cr3_cmp1_t cmp1;
    uint32_t plane_w;
    uint32_t plane_h;
    uint32_t tile_pw;
    uint32_t tile_ph;
    uint32_t tile_cols;
    uint32_t tile_rows;
    size_t per_band_ints;
    crx_tile_desc_t *tiles;
    crx_band_param_t *band_params;
    int32_t *band_scratch;
    int32_t *plane_row_buf;
    uint16_t *bayer_rows;
    uint32_t t_row;
    uint32_t y_in_tile;
    uint32_t plane_row_base;
    int tile_row_inited;
    int done;
};

void cr3_decoder_close(cr3_decoder_t *dec)
{
    if (!dec)
        return;
    cr3_alloc_t alloc = dec->alloc;
    if (dec->bayer_rows)    alloc.free(alloc.ctx, dec->bayer_rows);
    if (dec->plane_row_buf) alloc.free(alloc.ctx, dec->plane_row_buf);
    if (dec->band_scratch)  alloc.free(alloc.ctx, dec->band_scratch);
    if (dec->band_params)   alloc.free(alloc.ctx, dec->band_params);
    if (dec->tiles)         alloc.free(alloc.ctx, dec->tiles);
    alloc.free(alloc.ctx, dec);
}

cr3_err_t cr3_decoder_open(const cr3_io_t *io, const cr3_alloc_t *alloc,
                           const cr3_info_t *info, cr3_decoder_t **out_dec)
{
    if (out_dec)
        *out_dec = NULL;

    if (!io || !io->read || !io->seek || !alloc || !alloc->alloc || !alloc->free ||
        !info || !out_dec || !info->has_cmp1) {
        return CR3_ERR_ARG;
    }

    const cr3_cmp1_t *c = &info->cmp1;
    if (c->image_levels != 0u)
        return CR3_ERR_UNSUPPORTED_CRAW;

    if (c->n_planes != 4u || (c->enc_type != 0u && c->enc_type != 3u) ||
        c->n_bits < 9u || c->n_bits > 14u ||
        (c->f_width & 1u) || (c->f_height & 1u) ||
        (c->tile_width & 1u) || (c->tile_height & 1u) ||
        c->cfa_layout > 3u) {
        return CR3_ERR_UNSUPPORTED_CODEC;
    }

    if (info->raw_size < c->mdat_hdr_size || c->mdat_hdr_size == 0u ||
        c->mdat_hdr_size > (16u * 1024u * 1024u)) {
        return CR3_ERR_FORMAT;
    }

    uint32_t plane_w = c->f_width >> 1;
    uint32_t plane_h = c->f_height >> 1;
    uint32_t tile_pw = c->tile_width >> 1;
    uint32_t tile_ph = c->tile_height >> 1;

    if (tile_pw < 0x16u || tile_ph < 0x16u || plane_w > 0x7FFFu || plane_h > 0x7FFFu)
        return CR3_ERR_FORMAT;

    uint32_t tile_cols = (plane_w + tile_pw - 1u) / tile_pw;
    uint32_t tile_rows = (plane_h + tile_ph - 1u) / tile_ph;
    if (tile_cols > 0xFFu || tile_rows > 0xFFu ||
        plane_w - tile_pw * (tile_cols - 1u) < 0x16u ||
        plane_h - tile_ph * (tile_rows - 1u) < 0x16u) {
        return CR3_ERR_FORMAT;
    }

    cr3_decoder_t *dec = (cr3_decoder_t *)alloc->alloc(alloc->ctx, sizeof(cr3_decoder_t));
    if (!dec)
        return CR3_ERR_NOMEM;
    memset(dec, 0, sizeof(*dec));
    dec->io = *io;
    dec->alloc = *alloc;
    dec->cmp1 = *c;
    dec->plane_w = plane_w;
    dec->plane_h = plane_h;
    dec->tile_pw = tile_pw;
    dec->tile_ph = tile_ph;
    dec->tile_cols = tile_cols;
    dec->tile_rows = tile_rows;

    uint32_t n_tiles = tile_cols * tile_rows;
    uint8_t *hdr_buf = (uint8_t *)alloc->alloc(alloc->ctx, c->mdat_hdr_size);
    dec->tiles = (crx_tile_desc_t *)alloc->alloc(alloc->ctx, (size_t)n_tiles * sizeof(crx_tile_desc_t));
    if (!hdr_buf || !dec->tiles) {
        if (hdr_buf) alloc->free(alloc->ctx, hdr_buf);
        cr3_decoder_close(dec);
        return CR3_ERR_NOMEM;
    }
    memset(dec->tiles, 0, (size_t)n_tiles * sizeof(crx_tile_desc_t));

    if (dec->io.seek(dec->io.ctx, info->raw_offset) != 0) {
        alloc->free(alloc->ctx, hdr_buf);
        cr3_decoder_close(dec);
        return CR3_ERR_IO;
    }
    size_t got = 0;
    if (dec->io.read(dec->io.ctx, hdr_buf, c->mdat_hdr_size, &got) != 0 || got != c->mdat_hdr_size) {
        alloc->free(alloc->ctx, hdr_buf);
        cr3_decoder_close(dec);
        return CR3_ERR_IO;
    }

    cr3_err_t err = parse_mdat_headers(&dec->cmp1, hdr_buf, c->mdat_hdr_size, info->raw_offset,
                                       plane_w, plane_h, tile_pw, tile_ph,
                                       tile_cols, tile_rows, dec->tiles);
    alloc->free(alloc->ctx, hdr_buf);
    hdr_buf = NULL;
    if (err != CR3_OK) {
        cr3_decoder_close(dec);
        return err;
    }

    /* Streaming working buffers for one tile row at a time */
    size_t line_ints = (size_t)tile_pw + 2u;
    dec->per_band_ints = line_ints * 2u + (size_t)tile_pw;
    dec->band_params = (crx_band_param_t *)alloc->alloc(
        alloc->ctx, (size_t)tile_cols * 4u * sizeof(crx_band_param_t));
    dec->band_scratch = (int32_t *)alloc->alloc(
        alloc->ctx, (size_t)tile_cols * 4u * dec->per_band_ints * sizeof(int32_t));
    dec->plane_row_buf = (int32_t *)alloc->alloc(
        alloc->ctx, 4u * (size_t)plane_w * sizeof(int32_t));
    dec->bayer_rows = (uint16_t *)alloc->alloc(
        alloc->ctx, 2u * (size_t)c->f_width * sizeof(uint16_t));

    if (!dec->band_params || !dec->band_scratch || !dec->plane_row_buf || !dec->bayer_rows) {
        cr3_decoder_close(dec);
        return CR3_ERR_NOMEM;
    }

    *out_dec = dec;
    return CR3_OK;
}

static cr3_err_t init_tile_row(cr3_decoder_t *dec)
{
    for (uint32_t t_col = 0; t_col < dec->tile_cols; t_col++) {
        const crx_tile_desc_t *td = &dec->tiles[dec->t_row * dec->tile_cols + t_col];
        for (uint32_t p = 0; p < 4u; p++) {
            size_t idx = (size_t)t_col * 4u + p;
            crx_band_param_t *bp = &dec->band_params[idx];
            int32_t *scratch = dec->band_scratch + idx * dec->per_band_ints;

            memset(bp, 0, sizeof(*bp));
            memset(scratch, 0, dec->per_band_ints * sizeof(int32_t));
            bp->width = (int32_t)td->width;
            bp->height = (int32_t)td->height;
            bp->supports_partial = td->comps[p].supports_partial;
            bp->rounded_bits_mask = td->comps[p].rounded_bits_mask;
            bp->param_data = scratch;
            bp->non_progr_data = bp->supports_partial ? NULL : (scratch + ((size_t)td->width + 2u) * 2u);
            if (td->comps[p].subband_data_size == 0u) {
                bp->empty = 1;
            } else {
                bs_init(&bp->bs, &dec->io, td->comps[p].subband_mdat_offset, td->comps[p].subband_data_size);
                if (bp->bs.err)
                    return CR3_ERR_IO;
            }
        }
    }
    dec->y_in_tile = 0;
    dec->tile_row_inited = 1;
    return CR3_OK;
}

cr3_err_t cr3_decoder_step(cr3_decoder_t *dec, uint32_t max_plane_rows,
                           cr3_row_cb_t on_row, void *row_ctx, int *out_done)
{
    if (!dec || !on_row)
        return CR3_ERR_ARG;

    if (out_done)
        *out_done = dec->done;
    if (dec->done)
        return CR3_OK;

    int32_t *plane_lines[4] = {
        dec->plane_row_buf,
        dec->plane_row_buf + dec->plane_w,
        dec->plane_row_buf + 2u * dec->plane_w,
        dec->plane_row_buf + 3u * dec->plane_w
    };
    uint16_t *bayer_even = dec->bayer_rows;
    uint16_t *bayer_odd  = dec->bayer_rows + dec->cmp1.f_width;

    uint32_t steps = 0;
    while (dec->t_row < dec->tile_rows) {
        if (max_plane_rows > 0u && steps >= max_plane_rows)
            break;

        if (!dec->tile_row_inited) {
            cr3_err_t ierr = init_tile_row(dec);
            if (ierr != CR3_OK)
                return ierr;
        }

        uint32_t row_h = dec->tiles[dec->t_row * dec->tile_cols].height;
        while (dec->y_in_tile < row_h) {
            if (max_plane_rows > 0u && steps >= max_plane_rows)
                break;

            uint32_t col_x = 0;
            for (uint32_t t_col = 0; t_col < dec->tile_cols; t_col++) {
                const crx_tile_desc_t *td = &dec->tiles[dec->t_row * dec->tile_cols + t_col];
                for (uint32_t p = 0; p < 4u; p++) {
                    crx_band_param_t *bp = &dec->band_params[(size_t)t_col * 4u + p];
                    if (decode_band_line(bp, plane_lines[p] + col_x) != 0)
                        return CR3_ERR_FORMAT;
                }
                col_x += td->width;
            }

            convert_plane_row_to_bayer(&dec->cmp1, dec->plane_w, plane_lines, bayer_even, bayer_odd);

            uint32_t out_y = 2u * (dec->plane_row_base + dec->y_in_tile);
            if (on_row(row_ctx, out_y, bayer_even, dec->cmp1.f_width) != 0 ||
                on_row(row_ctx, out_y + 1u, bayer_odd, dec->cmp1.f_width) != 0) {
                return CR3_ERR_IO;
            }

            dec->y_in_tile++;
            steps++;
        }

        if (dec->y_in_tile >= row_h) {
            dec->plane_row_base += row_h;
            dec->t_row++;
            dec->y_in_tile = 0;
            dec->tile_row_inited = 0;
        }
    }

    if (dec->t_row >= dec->tile_rows)
        dec->done = 1;
    if (out_done)
        *out_done = dec->done;
    return CR3_OK;
}

cr3_err_t cr3_decode_lossless(const cr3_io_t *io, const cr3_alloc_t *alloc,
                              const cr3_info_t *info, cr3_row_cb_t on_row, void *row_ctx)
{
    cr3_decoder_t *dec = NULL;
    cr3_err_t err = cr3_decoder_open(io, alloc, info, &dec);
    if (err != CR3_OK)
        return err;
    int done = 0;
    err = cr3_decoder_step(dec, 0, on_row, row_ctx, &done);
    cr3_decoder_close(dec);
    return err;
}
