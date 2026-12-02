/* M11 consumer fixture: borrowed struct and slice parameters. */
#include <stdint.h>
#include <stdio.h>

#include "point.h"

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
    return 0;
}
