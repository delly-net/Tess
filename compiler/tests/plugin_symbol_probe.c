/* M12A white-box probe: a loaded plugin that lacks a requested symbol must
 * record R1102 in the runtime plugin error slot.
 *
 * The Tess contract hash covers the export surface, so a normally built
 * library cannot be "hash-matching but symbol-missing". This probe therefore
 * includes runtime.c directly and asks the loader for a symbol that no plugin
 * exports, verifying the exact error mapping without touching production code.
 *
 * Usage: plugin_symbol_probe <plugin-library> <fnv1a64-hash>
 */

#include <stdio.h>
#include "runtime.c"

int main(int argc, char **argv) {
    if (argc != 3) {
        fprintf(stderr, "usage: plugin_symbol_probe <library> <hash>\n");
        return 2;
    }

    void *handle = tess_plugin_open("probe", argv[1], 1, argv[2], NULL);
    if (handle == NULL) {
        fprintf(stderr, "plugin open failed: code=%lld message=%s\n",
                (long long)tess_plugin_error_code,
                tess_plugin_error_message == NULL ? "" : tess_plugin_error_message);
        return 3;
    }

    if (tess_plugin_symbol(handle, "tess_probe_symbol_that_does_not_exist") != NULL) {
        fprintf(stderr, "unexpectedly resolved a missing symbol\n");
        return 4;
    }
    if (tess_plugin_error_code != 1102) {
        fprintf(stderr, "expected R1102, got code=%lld\n",
                (long long)tess_plugin_error_code);
        return 5;
    }

    printf("R1102\n");
    return 0;
}
