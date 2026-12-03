/* Shared RSS helper for the M11 consumer fixtures.
 *
 * Returns the current resident set size in KiB (peak RSS on macOS/Linux),
 * or -1 when the platform cannot report it. Consumers use it to assert that
 * long string/array round-trip loops do not grow memory linearly.
 */
#ifndef TESS_CONSUMER_RSS_H
#define TESS_CONSUMER_RSS_H

#include <stdint.h>

#if defined(_WIN32)

#ifndef PSAPI_VERSION
#define PSAPI_VERSION 2
#endif

#include <windows.h>
#include <psapi.h>

static int64_t tess_consumer_rss_kb(void) {
    PROCESS_MEMORY_COUNTERS counters;
    if (GetProcessMemoryInfo(GetCurrentProcess(), &counters, sizeof(counters))) {
        return (int64_t)(counters.WorkingSetSize / 1024);
    }
    return -1;
}

#elif defined(__APPLE__)

#include <sys/resource.h>

static int64_t tess_consumer_rss_kb(void) {
    struct rusage usage;
    if (getrusage(RUSAGE_SELF, &usage) == 0) {
        return (int64_t)(usage.ru_maxrss / 1024);
    }
    return -1;
}

#else

#include <sys/resource.h>

static int64_t tess_consumer_rss_kb(void) {
    struct rusage usage;
    if (getrusage(RUSAGE_SELF, &usage) == 0) {
        return usage.ru_maxrss;
    }
    return -1;
}

#endif

#endif
