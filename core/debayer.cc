// The debayers of librtprocess (core/rtprocess) for Rust.
#include "rtprocess/librtprocess.h"
#include <vector>

// kind: 0 AMaZE, 1 RCD, 2 LMMSE, 3 IGV. raw: w x h, RGGB, 0 to 65535. spread: the highest clipping level of the colours divided by the lowest.
extern "C" int rushes_debayer(int kind, int w, int h, const float *raw, float *r, float *g, float *b, double spread)
{
    static const unsigned rggb[2][2] = {{0, 1}, {1, 2}};
    std::vector<const float *> in(h);
    std::vector<float *> red(h), green(h), blue(h);
    for (int y = 0; y < h; y++) {
        const size_t at = (size_t)y * w;
        in[y] = raw + at; red[y] = r + at; green[y] = g + at; blue[y] = b + at;
    }
    const auto on = [](double) { return false; };
    switch (kind) {
    case 0: return amaze_demosaic(w, h, 0, 0, w, h, in.data(), red.data(), green.data(), blue.data(), rggb, on, spread, 4, 65535.f, 65535.f);
    case 1: return rcd_demosaic(w, h, in.data(), red.data(), green.data(), blue.data(), rggb, on, 2, false, false);
    case 2: return lmmse_demosaic(w, h, in.data(), red.data(), green.data(), blue.data(), rggb, on, 1);
    case 3: return igv_demosaic(w, h, in.data(), red.data(), green.data(), blue.data(), rggb, on);
    }
    return -1;
}
