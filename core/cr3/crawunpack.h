/* SPDX-License-Identifier: GPL-2.0-or-later */
/* Unpacks what Canon's encoder leaves in memory: four compressed planes without any header. */
#ifndef CRAWUNPACK_H
#define CRAWUNPACK_H
#include <stddef.h>
#include <stdint.h>
/* plane, size: the four planes and their exact sizes in bytes. out: w x h values. cfa: 0 = RGGB, 1 = GRBG. Returns 0, or an error of cr3/. */
int craw_unpack(const uint8_t *const plane[4], const uint32_t size[4], int w, int h, int bits, int cfa, uint16_t *out);
#endif
