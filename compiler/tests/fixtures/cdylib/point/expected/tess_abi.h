#ifndef TESS_ABI_H
#define TESS_ABI_H

#include <stdint.h>
#include <stddef.h>

#define TESS_ABI_VERSION 1

typedef int32_t TessStatus;
enum {
    TESS_OK           = 0,
    TESS_ERR_PANIC    = 1,
    TESS_ERR_INVALID  = 2,
    TESS_ERR_TESS     = 3,
    TESS_ERR_INTERNAL = 4
};

typedef struct TessStrView {
    const uint8_t *data;
    int64_t len;
} TessStrView;

typedef struct TessSliceView {
    const void *data;
    int64_t len;
} TessSliceView;

typedef struct TessString TessString;
typedef struct TessArray  TessArray;

uint32_t    tess_abi_version(void);
TessStrView tess_abi_info(void);
TessStrView tess_abi_last_error(void);

TessStrView tess_abi_string_view(const TessString *s);
void        tess_abi_string_release(TessString *s);
TessSliceView tess_abi_array_view(const TessArray *a);
void        tess_abi_array_release(TessArray *a);

#endif
