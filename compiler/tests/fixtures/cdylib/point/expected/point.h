#ifndef TESS_POINT_H
#define TESS_POINT_H

#include "../tess_abi.h"

/* abi-version: 1; hash: fnv1a64:8c8d3f1ec46886f0 */
typedef struct POINT_POINT {
    int64_t x;
    int64_t y;
} Point;

TessStatus tess_point_sum(const Point * p, int64_t *out_ret);
TessStatus tess_point_sum_slice(TessSliceView xs, int64_t *out_ret);

#endif
