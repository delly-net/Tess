/* M11 consumer fixture: borrowed struct and slice parameters. */
#include <stdint.h>
#include <stdio.h>

#include "point.h"
#include "consumer_rss.h"

int main(void) {
    Point point = { 2, 3 };
    int64_t result = 0;
    if (tess_point_sum(&point, &result) != 0 || result != 5) {
        return 1;
    }
    int64_t values[3] = { 4, 5, 6 };
    TessSliceView slice = { values, 3 };
    if (tess_point_sum_slice(slice, &result) != 0 || result != 15) {
        return 2;
    }

    /* 10^5 borrowed-slice round-trips: each call copies the slice into a Tess
       array, so this catches boundary-copy leaks. */
    for (int i = 0; i < 2000; i++) {
        if (tess_point_sum_slice(slice, &result) != 0) {
            return 3;
        }
    }
    int64_t baseline_rss = tess_consumer_rss_kb();
    for (int i = 0; i < 100000; i++) {
        if (tess_point_sum_slice(slice, &result) != 0 || result != 15) {
            return 4;
        }
    }
    int64_t final_rss = tess_consumer_rss_kb();
    if (baseline_rss > 0 && final_rss > baseline_rss + 32 * 1024) {
        return 5;
    }
    return 0;
}
