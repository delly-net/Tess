/*
 * Tess M2 runtime: ARC-managed strings, console output and panic reporting.
 *
 * Strings are reference counted with copy-on-write semantics at the language
 * level. A `String` value is a `TessStr *`; every owned reference holds one
 * count. The compiler emits retain/release calls around copies, scopes and
 * calls.
 */

#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

typedef struct TessStr {
    int64_t rc;
    int64_t len;
    char *data;
} TessStr;

static TessStr *tess_str_alloc(int64_t len) {
    TessStr *s = (TessStr *)malloc(sizeof(TessStr));
    if (s == NULL) {
        fprintf(stderr, "panic[R1003]: out of memory\n");
        exit(1);
    }
    s->rc = 1;
    s->len = len;
    s->data = (char *)malloc((size_t)len + 1);
    if (s->data == NULL) {
        fprintf(stderr, "panic[R1003]: out of memory\n");
        exit(1);
    }
    s->data[len] = '\0';
    return s;
}

TessStr *tess_str_new(const char *data, int64_t len) {
    TessStr *s = tess_str_alloc(len);
    if (len > 0 && data != NULL) {
        memcpy(s->data, data, (size_t)len);
    }
    return s;
}

TessStr *tess_str_retain(TessStr *s) {
    if (s != NULL) {
        s->rc += 1;
    }
    return s;
}

void tess_str_release(TessStr *s) {
    if (s == NULL) {
        return;
    }
    s->rc -= 1;
    if (s->rc == 0) {
        free(s->data);
        free(s);
    }
}

TessStr *tess_str_concat(TessStr *a, TessStr *b) {
    if (a == NULL) {
        return tess_str_new(b == NULL ? NULL : b->data, b == NULL ? 0 : b->len);
    }
    if (b == NULL) {
        return tess_str_new(a->data, a->len);
    }
    TessStr *s = tess_str_alloc(a->len + b->len);
    memcpy(s->data, a->data, (size_t)a->len);
    memcpy(s->data + a->len, b->data, (size_t)b->len);
    return s;
}

int32_t tess_str_eq(TessStr *a, TessStr *b) {
    if (a == b) {
        return 1;
    }
    if (a == NULL || b == NULL) {
        return 0;
    }
    return a->len == b->len && memcmp(a->data, b->data, (size_t)a->len) == 0;
}

int32_t tess_str_cmp(TessStr *a, TessStr *b) {
    int64_t alen = a == NULL ? 0 : a->len;
    int64_t blen = b == NULL ? 0 : b->len;
    int64_t min = alen < blen ? alen : blen;
    if (min > 0) {
        int cmp = memcmp(a->data, b->data, (size_t)min);
        if (cmp != 0) {
            return cmp < 0 ? -1 : 1;
        }
    }
    if (alen == blen) {
        return 0;
    }
    return alen < blen ? -1 : 1;
}

int64_t tess_str_len(TessStr *s) {
    return s == NULL ? 0 : s->len;
}

int32_t tess_str_contains(TessStr *haystack, TessStr *needle) {
    if (needle == NULL || needle->len == 0) {
        return 1;
    }
    if (haystack == NULL || haystack->len < needle->len) {
        return 0;
    }
    for (int64_t i = 0; i + needle->len <= haystack->len; i++) {
        if (memcmp(haystack->data + i, needle->data, (size_t)needle->len) == 0) {
            return 1;
        }
    }
    return 0;
}

int32_t tess_str_starts_with(TessStr *s, TessStr *prefix) {
    if (prefix == NULL || prefix->len == 0) {
        return 1;
    }
    if (s == NULL || s->len < prefix->len) {
        return 0;
    }
    return memcmp(s->data, prefix->data, (size_t)prefix->len) == 0;
}

int32_t tess_str_ends_with(TessStr *s, TessStr *suffix) {
    if (suffix == NULL || suffix->len == 0) {
        return 1;
    }
    if (s == NULL || s->len < suffix->len) {
        return 0;
    }
    return memcmp(s->data + (s->len - suffix->len), suffix->data, (size_t)suffix->len) == 0;
}

TessStr *tess_str_trim(TessStr *s) {
    if (s == NULL) {
        return tess_str_new(NULL, 0);
    }
    int64_t start = 0;
    int64_t end = s->len;
    while (start < end && (s->data[start] == ' ' || s->data[start] == '\t' ||
                           s->data[start] == '\n' || s->data[start] == '\r')) {
        start++;
    }
    while (end > start && (s->data[end - 1] == ' ' || s->data[end - 1] == '\t' ||
                           s->data[end - 1] == '\n' || s->data[end - 1] == '\r')) {
        end--;
    }
    return tess_str_new(s->data + start, end - start);
}

TessStr *tess_str_to_upper(TessStr *s) {
    TessStr *out = tess_str_new(s == NULL ? NULL : s->data, s == NULL ? 0 : s->len);
    for (int64_t i = 0; i < out->len; i++) {
        if (out->data[i] >= 'a' && out->data[i] <= 'z') {
            out->data[i] = (char)(out->data[i] - 'a' + 'A');
        }
    }
    return out;
}

TessStr *tess_str_to_lower(TessStr *s) {
    TessStr *out = tess_str_new(s == NULL ? NULL : s->data, s == NULL ? 0 : s->len);
    for (int64_t i = 0; i < out->len; i++) {
        if (out->data[i] >= 'A' && out->data[i] <= 'Z') {
            out->data[i] = (char)(out->data[i] - 'A' + 'a');
        }
    }
    return out;
}

TessStr *tess_i64_to_str(int64_t value) {
    char buffer[32];
    int written = snprintf(buffer, sizeof(buffer), "%lld", (long long)value);
    if (written < 0) {
        return tess_str_new(NULL, 0);
    }
    return tess_str_new(buffer, (int64_t)written);
}

TessStr *tess_bool_to_str(int32_t value) {
    if (value != 0) {
        return tess_str_new("true", 4);
    }
    return tess_str_new("false", 5);
}

void tess_print(TessStr *s) {
    if (s != NULL && s->len > 0) {
        fwrite(s->data, 1, (size_t)s->len, stdout);
    }
}

void tess_eprint(TessStr *s) {
    if (s != NULL && s->len > 0) {
        fwrite(s->data, 1, (size_t)s->len, stderr);
    }
}

void tess_eprintln(TessStr *s) {
    tess_eprint(s);
    fputc('\n', stderr);
}

void tess_flush(void) {
    fflush(stdout);
    fflush(stderr);
}

void tess_panic(TessStr *message) {
    fflush(stdout);
    fputs("panic[R1003]: ", stderr);
    if (message != NULL && message->len > 0) {
        fwrite(message->data, 1, (size_t)message->len, stderr);
    }
    fputc('\n', stderr);
    exit(1);
}

void tess_panic_overflow(void) {
    fflush(stdout);
    fputs("panic[R1001]: integer overflow\n", stderr);
    exit(1);
}

void tess_panic_div_zero(void) {
    fflush(stdout);
    fputs("panic[R1003]: division by zero\n", stderr);
    exit(1);
}

void tess_exit(int32_t code) {
    tess_flush();
    exit(code);
}
