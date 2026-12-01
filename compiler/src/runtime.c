/*
 * Tess M2 runtime: ARC-managed strings, console output and panic reporting.
 *
 * Strings are reference counted with copy-on-write semantics at the language
 * level. A `String` value is a `TessStr *`; every owned reference holds one
 * count. The compiler emits retain/release calls around copies, scopes and
 * calls.
 */

#include <errno.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

/* A dynamic array view: { int64_t len; void *data; }. The compiler uses the
 * same layout for `[T]` and `[T; N]`. */
typedef struct TessArray {
    int64_t len;
    void *data;
} TessArray;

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

/* -------------------------------------------------------------------------
 * M3: allocation, standard library and test-runner helpers.
 * ---------------------------------------------------------------------- */

void *tess_alloc(int64_t size) {
    if (size <= 0) {
        size = 1;
    }
    void *memory = calloc(1, (size_t)size);
    if (memory == NULL) {
        fprintf(stderr, "panic[R1003]: out of memory\n");
        exit(1);
    }
    return memory;
}

void tess_free(void *pointer) {
    free(pointer);
}

TessArray *tess_array_clone(TessArray *source, int64_t elem_size) {
    if (source == NULL) {
        return NULL;
    }
    TessArray *copy = (TessArray *)malloc(sizeof(TessArray));
    if (copy == NULL) {
        fprintf(stderr, "panic[R1003]: out of memory\n");
        exit(1);
    }
    copy->len = source->len;
    if (source->len <= 0 || source->data == NULL) {
        copy->data = NULL;
        return copy;
    }
    int64_t bytes = source->len * elem_size;
    copy->data = malloc((size_t)bytes);
    if (copy->data == NULL) {
        fprintf(stderr, "panic[R1003]: out of memory\n");
        exit(1);
    }
    memcpy(copy->data, source->data, (size_t)bytes);
    return copy;
}

char *tess_str_data(TessStr *s) {
    return s == NULL ? NULL : s->data;
}

int64_t tess_cstr_len(const char *s) {
    return s == NULL ? 0 : (int64_t)strlen(s);
}

static int32_t tess_argc = 0;
static char **tess_argv = NULL;

void tess_set_args(int32_t argc, char **argv) {
    tess_argc = argc;
    tess_argv = argv;
}

TessArray *tess_cli_args(void) {
    TessArray *array = (TessArray *)malloc(sizeof(TessArray));
    if (array == NULL) {
        fprintf(stderr, "panic[R1003]: out of memory\n");
        exit(1);
    }
    array->len = tess_argc;
    if (tess_argc <= 0) {
        array->data = NULL;
        return array;
    }
    TessStr **items = (TessStr **)malloc(sizeof(TessStr *) * (size_t)tess_argc);
    if (items == NULL) {
        fprintf(stderr, "panic[R1003]: out of memory\n");
        exit(1);
    }
    for (int32_t index = 0; index < tess_argc; index++) {
        const char *text = tess_argv[index] == NULL ? "" : tess_argv[index];
        items[index] = tess_str_new(text, (int64_t)strlen(text));
    }
    array->data = items;
    return array;
}

int64_t tess_test_index(int32_t argc, char **argv) {
    if (argc < 2 || argv[1] == NULL) {
        return -1;
    }
    return (int64_t)strtoll(argv[1], NULL, 10);
}

static char tess_error_buffer[512];

const char *tess_last_error(void) {
    if (tess_error_buffer[0] == '\0') {
        return "unknown error";
    }
    return tess_error_buffer;
}

static void tess_set_error(const char *what, const char *path) {
    int code = errno;
    snprintf(tess_error_buffer, sizeof(tess_error_buffer), "%s `%s` failed: %s", what,
             path == NULL ? "" : path, strerror(code));
}

static char *tess_dup_path(const char *data, int64_t len) {
    char *path = (char *)malloc((size_t)len + 1);
    if (path == NULL) {
        return NULL;
    }
    if (len > 0 && data != NULL) {
        memcpy(path, data, (size_t)len);
    }
    path[len] = '\0';
    return path;
}

char *tess_fs_read_text(const char *path_data, int64_t path_len, int64_t *out_len) {
    char *path = tess_dup_path(path_data, path_len);
    if (path == NULL) {
        snprintf(tess_error_buffer, sizeof(tess_error_buffer), "out of memory");
        return NULL;
    }
    FILE *file = fopen(path, "rb");
    if (file == NULL) {
        tess_set_error("open", path);
        free(path);
        return NULL;
    }
    if (fseek(file, 0, SEEK_END) != 0) {
        tess_set_error("seek", path);
        fclose(file);
        free(path);
        return NULL;
    }
    long size = ftell(file);
    if (size < 0) {
        tess_set_error("tell", path);
        fclose(file);
        free(path);
        return NULL;
    }
    rewind(file);
    char *buffer = (char *)malloc((size_t)size + 1);
    if (buffer == NULL) {
        snprintf(tess_error_buffer, sizeof(tess_error_buffer), "out of memory");
        fclose(file);
        free(path);
        return NULL;
    }
    size_t read = fread(buffer, 1, (size_t)size, file);
    fclose(file);
    free(path);
    if (read != (size_t)size) {
        tess_set_error("read", "");
        free(buffer);
        return NULL;
    }
    buffer[size] = '\0';
    if (out_len != NULL) {
        *out_len = (int64_t)size;
    }
    return buffer;
}

int32_t tess_fs_write_text(const char *path_data, int64_t path_len, const char *text_data,
                           int64_t text_len) {
    char *path = tess_dup_path(path_data, path_len);
    if (path == NULL) {
        snprintf(tess_error_buffer, sizeof(tess_error_buffer), "out of memory");
        return -1;
    }
    FILE *file = fopen(path, "wb");
    if (file == NULL) {
        tess_set_error("open", path);
        free(path);
        return -1;
    }
    size_t written = text_len > 0 ? fwrite(text_data, 1, (size_t)text_len, file) : 0;
    int close_result = fclose(file);
    if (written != (size_t)text_len || close_result != 0) {
        tess_set_error("write", path);
        free(path);
        return -1;
    }
    free(path);
    return 0;
}

int32_t tess_fs_copy(const char *from_data, int64_t from_len, const char *to_data,
                     int64_t to_len) {
    int64_t size = 0;
    char *buffer = tess_fs_read_text(from_data, from_len, &size);
    if (buffer == NULL) {
        return -1;
    }
    int32_t result = tess_fs_write_text(to_data, to_len, buffer, size);
    free(buffer);
    return result;
}

int32_t tess_fs_exists(const char *path_data, int64_t path_len) {
    char *path = tess_dup_path(path_data, path_len);
    if (path == NULL) {
        return 0;
    }
    FILE *file = fopen(path, "rb");
    free(path);
    if (file == NULL) {
        return 0;
    }
    fclose(file);
    return 1;
}

void tess_report_error(TessStr *message) {
    fflush(stdout);
    fputs("error: ", stderr);
    if (message != NULL && message->len > 0) {
        fwrite(message->data, 1, (size_t)message->len, stderr);
    }
    fputc('\n', stderr);
    fflush(stderr);
}
