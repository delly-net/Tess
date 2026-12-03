/* M11 consumer fixture: exercises exports, ownership, errors and panic. */
#include <stdint.h>
#include <string.h>

#include "math.h"
#include "consumer_rss.h"

int main(void) {
    int64_t result = 0;
    if (tess_math_add(2, 3, &result) != 0 || result != 5) {
        return 10;
    }

    TessStrView name = { (const uint8_t *)"abc", 3 };
    TessString *text = 0;
    if (tess_math_greet(name, &text) != 0) {
        return 11;
    }
    TessStrView view = tess_abi_string_view(text);
    if (view.len != 9 || memcmp(view.data, "Hello, 3!", 9) != 0) {
        return 12;
    }
    tess_abi_string_release(text);

    if (tess_math_always_err(&result) != 3) {
        return 13;
    }
    TessStrView error = tess_abi_last_error();
    if (error.len == 0) {
        return 14;
    }

    if (tess_math_boom(&result) != 1) {
        return 15;
    }

    if (tess_abi_version() != 1) {
        return 16;
    }

    /* 10^5 string round-trips: completes without crash, double free or
       linear memory growth. Warm up before taking the baseline so allocator
       caches do not look like a leak. */
    for (int i = 0; i < 2000; i++) {
        TessString *warm_text = 0;
        if (tess_math_greet(name, &warm_text) != 0) {
            return 19;
        }
        tess_abi_string_release(warm_text);
    }
    int64_t baseline_rss = tess_consumer_rss_kb();
    for (int i = 0; i < 100000; i++) {
        TessString *loop_text = 0;
        if (tess_math_greet(name, &loop_text) != 0) {
            return 17;
        }
        TessStrView loop_view = tess_abi_string_view(loop_text);
        if (loop_view.len != 9) {
            return 18;
        }
        tess_abi_string_release(loop_text);
    }
    int64_t final_rss = tess_consumer_rss_kb();
    if (baseline_rss > 0 && final_rss > baseline_rss + 32 * 1024) {
        return 20;
    }

    return 0;
}
