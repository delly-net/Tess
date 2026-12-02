#ifndef TESS_MATH_H
#define TESS_MATH_H

#include "../tess_abi.h"

/* abi-version: 1; hash: fnv1a64:dfdb93a6a0d29f41 */
TessStatus tess_math_add(int64_t a, int64_t b, int64_t *out_ret);
TessStatus tess_math_always_err(int64_t *out_ret);
TessStatus tess_math_always_ok(int64_t value, int64_t *out_ret);
TessStatus tess_math_boom(int64_t *out_ret);
TessStatus tess_math_greet(TessStrView name, TessString* *out_ret);
TessStatus tess_math_noop();
TessStatus tess_math_version(TessString* *out_ret);

#endif
