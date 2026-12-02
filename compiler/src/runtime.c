/*
 * Tess runtime (M2–M4): ARC-managed strings, console output, structured panic
 * reporting, arrays, standard-library primitives and test helpers.
 *
 * Strings are reference counted with copy-on-write semantics at the language
 * level. A `String` value is a `TessStr *`; every owned reference holds one
 * count. The compiler emits retain/release calls around copies, scopes and
 * calls.
 */

#include <errno.h>
#include <setjmp.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

#ifdef _WIN32
#include <fcntl.h>
#include <io.h>
#include <process.h>
#include <windows.h>
#define TESS_GETPID _getpid
#else
#include <errno.h>
#include <signal.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <unistd.h>
#define TESS_GETPID getpid
#endif

/* A dynamic array view: { int64_t len; void *data; }. The compiler uses the
 * same layout for `[T]` and `[T; N]`. */
typedef struct TessArray {
    int64_t len;
    void *data;
} TessArray;

/* M5 copy-on-write buffer header. `TessArray.data` points just past this
 * header; sharing a buffer only bumps `rc`. */
typedef struct TessArrayBuf {
    int64_t rc;
    int64_t elem_size;
    int64_t cap;
    int32_t is_string;
    int32_t reserved;
} TessArrayBuf;

/* Minimum capacity granted to the first `push` on an empty array. */
#define TESS_ARRAY_INITIAL_CAP 4

void *tess_array_buf_new(int64_t len, int64_t elem_size, int32_t is_string) {
    if (len <= 0 || elem_size <= 0) {
        return NULL;
    }
    size_t bytes = sizeof(TessArrayBuf) + (size_t)len * (size_t)elem_size;
    TessArrayBuf *buf = (TessArrayBuf *)calloc(1, bytes);
    if (buf == NULL) {
        fprintf(stderr, "panic[R1003]: out of memory\n");
        exit(1);
    }
    buf->rc = 1;
    buf->elem_size = elem_size;
    buf->cap = len;
    buf->is_string = is_string;
    return (void *)(buf + 1);
}

static TessArrayBuf *tess_array_buf_of(void *data) {
    return data == NULL ? NULL : ((TessArrayBuf *)data) - 1;
}

/* Ensure `data` can hold at least `min_cap` elements and return the data
 * pointer to use. Capacity doubles so repeated `push` is amortised O(1)
 * instead of allocating an exact-size buffer on every element. When growth is
 * needed a fresh buffer is allocated and the first `live_len` elements are
 * copied; the old buffer is intentionally left alive because a shallow-copied
 * composite may still hold a separate 16-byte array shell pointing at it (see
 * the nested-array limitation in README). The geometric growth bounds the
 * retained memory to O(n) per array. `[String]` payload pointers are moved
 * verbatim: ownership travels to the new buffer and the old buffer is never
 * released, so the payload is neither retained nor released twice. */
void *tess_array_buf_reserve(
    void *data,
    int64_t live_len,
    int64_t min_cap,
    int64_t elem_size,
    int32_t is_string) {
    if (min_cap <= 0 || elem_size <= 0) {
        return data;
    }
    if (data == NULL) {
        int64_t initial = min_cap < TESS_ARRAY_INITIAL_CAP ? TESS_ARRAY_INITIAL_CAP : min_cap;
        return tess_array_buf_new(initial, elem_size, is_string);
    }
    TessArrayBuf *buf = tess_array_buf_of(data);
    if (buf->cap >= min_cap) {
        return data;
    }
    int64_t new_cap = buf->cap > 0 ? buf->cap : 1;
    while (new_cap < min_cap) {
        if (new_cap > INT64_MAX / 2) {
            new_cap = min_cap;
            break;
        }
        new_cap *= 2;
    }
    if (new_cap < TESS_ARRAY_INITIAL_CAP) {
        new_cap = TESS_ARRAY_INITIAL_CAP;
    }
    void *grown = tess_array_buf_new(new_cap, elem_size, is_string);
    if (grown == NULL) {
        fprintf(stderr, "panic[R1003]: out of memory\n");
        exit(1);
    }
    if (live_len > 0) {
        memcpy(grown, data, (size_t)live_len * (size_t)elem_size);
    }
    return grown;
}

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

static void tess_array_buf_release(void *data, int64_t live_len) {
    TessArrayBuf *buf = tess_array_buf_of(data);
    if (buf == NULL) {
        return;
    }
    buf->rc -= 1;
    if (buf->rc > 0) {
        return;
    }
    if (buf->is_string) {
        TessStr **items = (TessStr **)data;
        for (int64_t i = 0; i < live_len; i++) {
            tess_str_release(items[i]);
        }
    }
    free(buf);
}

/* Release one array value held by a local variable or parameter. The 16-byte
 * array object itself is not freed (composites keep process-lifetime shells),
 * but the shared buffer and its `[String]` payload are reclaimed. */
void tess_array_release(TessArray *array) {
    if (array == NULL || array->data == NULL) {
        return;
    }
    tess_array_buf_release(array->data, array->len);
    array->data = NULL;
}

/* Release a loop-snapshot array object created by `tess_array_clone` for
 * `for ... in`; the object is uniquely owned by the loop. */
void tess_array_release_temp(TessArray *array) {
    if (array == NULL) {
        return;
    }
    tess_array_release(array);
    free(array);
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

/* Shortest-ish `%g` formatting shared by both float widths. The two compilers
 * call the same runtime, so their output is identical by construction. */
static TessStr *tess_float_to_str(double value, int digits) {
    char buffer[64];
    int written = snprintf(buffer, sizeof(buffer), "%.*g", digits, value);
    if (written < 0) {
        return tess_str_new(NULL, 0);
    }
    if ((size_t)written >= sizeof(buffer)) {
        written = (int)(sizeof(buffer) - 1);
    }
    return tess_str_new(buffer, (int64_t)written);
}

TessStr *tess_f64_to_str(double value) {
    return tess_float_to_str(value, 15);
}

TessStr *tess_f32_to_str(float value) {
    return tess_float_to_str((double)value, 7);
}

/* Encode one Unicode scalar value as UTF-8. Returns the byte length. */
static int tess_utf8_encode(uint32_t code, char *out) {
    if (code <= 0x7Fu) {
        out[0] = (char)code;
        return 1;
    }
    if (code <= 0x7FFu) {
        out[0] = (char)(0xC0u | (code >> 6));
        out[1] = (char)(0x80u | (code & 0x3Fu));
        return 2;
    }
    if (code <= 0xFFFFu) {
        out[0] = (char)(0xE0u | (code >> 12));
        out[1] = (char)(0x80u | ((code >> 6) & 0x3Fu));
        out[2] = (char)(0x80u | (code & 0x3Fu));
        return 3;
    }
    out[0] = (char)(0xF0u | (code >> 18));
    out[1] = (char)(0x80u | ((code >> 12) & 0x3Fu));
    out[2] = (char)(0x80u | ((code >> 6) & 0x3Fu));
    out[3] = (char)(0x80u | (code & 0x3Fu));
    return 4;
}

TessStr *tess_char_to_str(int32_t value) {
    uint32_t code = (uint32_t)value;
    if (code > 0x10FFFFu || (code >= 0xD800u && code <= 0xDFFFu)) {
        code = 0xFFFDu;
    }
    char buffer[4];
    int len = tess_utf8_encode(code, buffer);
    return tess_str_new(buffer, (int64_t)len);
}

/* Decode the first UTF-8 scalar in `text`. Invalid input yields U+FFFD. */
static uint32_t tess_utf8_decode_first(const unsigned char *text) {
    if (text == NULL || text[0] == 0) {
        return 0xFFFDu;
    }
    unsigned char b0 = text[0];
    if ((b0 & 0x80u) == 0) {
        return b0;
    }
    uint32_t code = 0xFFFDu;
    int extra = 0;
    if ((b0 & 0xE0u) == 0xC0u) {
        code = b0 & 0x1Fu;
        extra = 1;
    } else if ((b0 & 0xF0u) == 0xE0u) {
        code = b0 & 0x0Fu;
        extra = 2;
    } else if ((b0 & 0xF8u) == 0xF0u) {
        code = b0 & 0x07u;
        extra = 3;
    } else {
        return 0xFFFDu;
    }
    for (int i = 1; i <= extra; i++) {
        unsigned char b = text[i];
        if ((b & 0xC0u) != 0x80u) {
            return 0xFFFDu;
        }
        code = (code << 6) | (b & 0x3Fu);
    }
    return code;
}

static int tess_hex_digit(unsigned char c) {
    if (c >= '0' && c <= '9') {
        return c - '0';
    }
    if (c >= 'a' && c <= 'f') {
        return c - 'a' + 10;
    }
    if (c >= 'A' && c <= 'F') {
        return c - 'A' + 10;
    }
    return -1;
}

/* Character-literal payload (raw text between the single quotes) to codepoint.
 * Handles the simple escapes plus `\u{...}`; otherwise decodes one UTF-8
 * scalar. The bootstrap lexer stores the raw literal text. */
int32_t tess_char_code(const char *text) {
    if (text == NULL || text[0] == 0) {
        return 0xFFFD;
    }
    const unsigned char *raw = (const unsigned char *)text;
    if (raw[0] == '\\' && raw[1] != 0) {
        unsigned char escape = raw[1];
        switch (escape) {
        case 'n':
            return 10;
        case 'r':
            return 13;
        case 't':
            return 9;
        case '0':
            return 0;
        case '\\':
            return 92;
        case '\'':
            return 39;
        case '"':
            return 34;
        case 'u': {
            if (raw[2] != '{') {
                return 0xFFFD;
            }
            uint32_t code = 0;
            int any = 0;
            int i = 3;
            while (raw[i] != 0 && raw[i] != '}') {
                int digit = tess_hex_digit(raw[i]);
                if (digit < 0) {
                    return 0xFFFD;
                }
                code = code * 16u + (uint32_t)digit;
                any = 1;
                i++;
            }
            if (!any || raw[i] != '}' || code > 0x10FFFFu
                || (code >= 0xD800u && code <= 0xDFFFu)) {
                return 0xFFFD;
            }
            return (int32_t)code;
        }
        default:
            return 0xFFFD;
        }
    }
    return (int32_t)tess_utf8_decode_first(raw);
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

/* -------------------------------------------------------------------------
 * M4: structured panic context and Tess-level stack frames.
 * ---------------------------------------------------------------------- */

#define TESS_MAX_FRAMES 64

static const char *tess_src_file = NULL;
static int64_t tess_src_line = 0;
static int64_t tess_src_col = 0;
static int32_t tess_json_errors = 0;
static const char *tess_frame_names[TESS_MAX_FRAMES];
static int64_t tess_frame_lines[TESS_MAX_FRAMES];
static int32_t tess_frame_count = 0;

void tess_set_loc(const char *file, int32_t line, int32_t column) {
    if (file != NULL) {
        tess_src_file = file;
    }
    tess_src_line = (int64_t)line;
    tess_src_col = (int64_t)column;
}

void tess_set_json_errors(int32_t enabled) {
    tess_json_errors = enabled != 0;
}

void tess_frame_push(const char *name, int32_t line) {
    if (tess_frame_count < TESS_MAX_FRAMES) {
        tess_frame_names[tess_frame_count] = name == NULL ? "?" : name;
        tess_frame_lines[tess_frame_count] = (int64_t)line;
        tess_frame_count += 1;
    }
}

void tess_frame_pop(void) {
    if (tess_frame_count > 0) {
        tess_frame_count -= 1;
    }
}

static void tess_json_write_string(FILE *out, const char *data, int64_t len) {
    fputc('"', out);
    for (int64_t i = 0; i < len; i++) {
        unsigned char ch = (unsigned char)data[i];
        switch (ch) {
        case '"':
            fputs("\\\"", out);
            break;
        case '\\':
            fputs("\\\\", out);
            break;
        case '\n':
            fputs("\\n", out);
            break;
        case '\r':
            fputs("\\r", out);
            break;
        case '\t':
            fputs("\\t", out);
            break;
        default:
            if (ch < 0x20) {
                fprintf(out, "\\u%04x", (unsigned)ch);
            } else {
                fputc((char)ch, out);
            }
            break;
        }
    }
    fputc('"', out);
}

static const char *tess_src_file_name(void) {
    return tess_src_file == NULL ? "" : tess_src_file;
}

/* -------------------------------------------------------------------------
 * M11: dynamic-library (cdylib) boundary. Compiled only with TESS_CDYLIB so
 * executable builds keep their existing panic semantics (report and exit).
 * ---------------------------------------------------------------------- */

#ifdef TESS_CDYLIB
static jmp_buf tess_ffi_jmp;
static int tess_ffi_active = 0;
static TessStr *tess_ffi_error = NULL;
typedef TessStr TessString;

jmp_buf *tess_ffi_jmp_buffer(void) {
    return &tess_ffi_jmp;
}

void tess_ffi_guard_arm(void) {
    tess_ffi_active = 1;
}

void tess_ffi_guard_disarm(void) {
    tess_ffi_active = 0;
}

static size_t tess_ffi_escape(char *out, size_t at, const char *data, int64_t len) {
    for (int64_t i = 0; i < len; i++) {
        unsigned char ch = (unsigned char)data[i];
        switch (ch) {
        case '"':
            out[at++] = '\\';
            out[at++] = '"';
            break;
        case '\\':
            out[at++] = '\\';
            out[at++] = '\\';
            break;
        case '\n':
            out[at++] = '\\';
            out[at++] = 'n';
            break;
        case '\r':
            out[at++] = '\\';
            out[at++] = 'r';
            break;
        case '\t':
            out[at++] = '\\';
            out[at++] = 't';
            break;
        default:
            if (ch < 0x20) {
                static const char hex[] = "0123456789abcdef";
                out[at++] = '\\';
                out[at++] = 'u';
                out[at++] = '0';
                out[at++] = '0';
                out[at++] = hex[(ch >> 4) & 0xF];
                out[at++] = hex[ch & 0xF];
            } else {
                out[at++] = (char)ch;
            }
            break;
        }
    }
    return at;
}

/* `code_literal` is JSON for the code: `9002` or `"R1003"`. */
static void tess_ffi_store_error(const char *code_literal, const char *message, int64_t len) {
    if (tess_ffi_error != NULL) {
        tess_str_release(tess_ffi_error);
        tess_ffi_error = NULL;
    }
    size_t cap = 64 + (size_t)len * 6 + 1;
    char *buffer = (char *)malloc(cap);
    if (buffer == NULL) {
        return;
    }
    size_t at = 0;
    at += (size_t)snprintf(buffer + at, cap - at, "{\"code\":%s,\"message\":\"", code_literal);
    at = tess_ffi_escape(buffer, at, message == NULL ? "" : message, message == NULL ? 0 : len);
    buffer[at++] = '"';
    buffer[at++] = '}';
    buffer[at] = '\0';
    tess_ffi_error = tess_str_new(buffer, (int64_t)at);
    free(buffer);
}

void tess_ffi_set_error(int32_t code, const char *message, int64_t len) {
    char code_literal[32];
    snprintf(code_literal, sizeof(code_literal), "%d", (int)code);
    tess_ffi_store_error(code_literal, message, len);
}

void tess_ffi_set_error_from_handle(int32_t code, TessString *message) {
    if (message == NULL) {
        tess_ffi_set_error(code, "", 0);
        return;
    }
    tess_ffi_set_error(code, message->data, message->len);
}

void tess_ffi_set_invalid(const char *message) {
    tess_ffi_store_error("9002", message, (int64_t)strlen(message));
}
#endif

static void tess_report_panic(const char *code, const char *message, int64_t len) {
#ifdef TESS_CDYLIB
    if (tess_ffi_active) {
        tess_ffi_active = 0;
        char code_literal[32];
        snprintf(code_literal, sizeof(code_literal), "\"%s\"", code);
        tess_ffi_store_error(code_literal, message, len);
        longjmp(tess_ffi_jmp, 1);
    }
#endif
    fflush(stdout);
    if (tess_json_errors) {
        const char *file = tess_src_file_name();
        int64_t flen = (int64_t)strlen(file);
        fputs("{\"code\":", stderr);
        tess_json_write_string(stderr, code, (int64_t)strlen(code));
        fputs(",\"severity\":\"error\",\"message\":", stderr);
        tess_json_write_string(stderr, message == NULL ? "" : message, len);
        fputs(",\"span\":{\"file\":", stderr);
        tess_json_write_string(stderr, file, flen);
        fprintf(stderr,
                ",\"start\":{\"line\":%lld,\"column\":%lld},\"end\":{\"line\":%lld,"
                "\"column\":%lld}},\"notes\":[],\"fixes\":[],\"stack\":[",
                (long long)tess_src_line, (long long)tess_src_col,
                (long long)tess_src_line, (long long)tess_src_col);
        for (int32_t i = 0; i < tess_frame_count; i++) {
            if (i > 0) {
                fputc(',', stderr);
            }
            fputs("{\"function\":", stderr);
            const char *name = tess_frame_names[i];
            tess_json_write_string(stderr, name, (int64_t)strlen(name));
            fprintf(stderr, ",\"line\":%lld}", (long long)tess_frame_lines[i]);
        }
        fputs("]}\n", stderr);
        fflush(stderr);
        exit(1);
    }

    fprintf(stderr, "panic[%s]: ", code);
    if (message != NULL && len > 0) {
        fwrite(message, 1, (size_t)len, stderr);
    }
    if (tess_src_file != NULL && tess_src_line > 0) {
        fprintf(stderr, "\n  --> %s:%lld:%lld", tess_src_file,
                (long long)tess_src_line, (long long)tess_src_col);
    }
    if (tess_frame_count > 0) {
        fputs("\nstack:\n", stderr);
        for (int32_t i = 0; i < tess_frame_count; i++) {
            const char *name = tess_frame_names[i];
            if (tess_src_file != NULL && tess_frame_lines[i] > 0) {
                fprintf(stderr, "  %s at %s:%lld\n", name, tess_src_file,
                        (long long)tess_frame_lines[i]);
            } else {
                fprintf(stderr, "  %s\n", name);
            }
        }
        fputc('\n', stderr);
    } else {
        fputc('\n', stderr);
    }
    fflush(stderr);
    exit(1);
}

void tess_panic(TessStr *message) {
    if (message == NULL) {
        tess_report_panic("R1003", "", 0);
        return;
    }
    tess_report_panic("R1003", message->data, message->len);
}

void tess_panic_overflow(void) {
    tess_report_panic("R1001", "integer overflow", 16);
}

void tess_panic_div_zero(void) {
    tess_report_panic("R1003", "division by zero", 16);
}

void tess_panic_bounds(int64_t index, int64_t length) {
    char buffer[128];
    int written = snprintf(buffer, sizeof(buffer),
                           "index out of bounds: index %lld, length %lld",
                           (long long)index, (long long)length);
    if (written < 0) {
        written = 0;
    }
    tess_report_panic("R1002", buffer, (int64_t)written);
}

void tess_exit(int32_t code) {
    tess_flush();
    exit(code);
}

/* -------------------------------------------------------------------------
 * M11: public C ABI symbols. Only compiled into cdylibs (`TESS_CDYLIB`).
 * `tess_abi_version` and `tess_abi_info` are generated per library in
 * `abi_info.c`; the remaining helpers live here.
 * ---------------------------------------------------------------------- */

#ifdef TESS_CDYLIB
typedef struct TessStrView {
    const unsigned char *data;
    int64_t len;
} TessStrView;

typedef struct TessSliceView {
    const void *data;
    int64_t len;
} TessSliceView;

#if defined(_WIN32)
#define TESS_ABI_EXPORT __declspec(dllexport)
#else
#define TESS_ABI_EXPORT __attribute__((visibility("default")))
#endif

TESS_ABI_EXPORT TessStrView tess_abi_last_error(void) {
    TessStrView view;
    if (tess_ffi_error == NULL) {
        view.data = (const unsigned char *)"";
        view.len = 0;
    } else {
        view.data = (const unsigned char *)tess_ffi_error->data;
        view.len = tess_ffi_error->len;
    }
    return view;
}

TESS_ABI_EXPORT TessStrView tess_abi_string_view(const TessString *s) {
    TessStrView view;
    if (s == NULL) {
        view.data = NULL;
        view.len = 0;
    } else {
        view.data = (const unsigned char *)s->data;
        view.len = s->len;
    }
    return view;
}

TESS_ABI_EXPORT void tess_abi_string_release(TessString *s) {
    tess_str_release(s);
}

TESS_ABI_EXPORT TessSliceView tess_abi_array_view(const TessArray *a) {
    TessSliceView view;
    if (a == NULL) {
        view.data = NULL;
        view.len = 0;
    } else {
        view.data = a->data;
        view.len = a->len;
    }
    return view;
}

TESS_ABI_EXPORT void tess_abi_array_release(TessArray *a) {
    tess_array_release(a);
}

/* Copy a borrowed C slice into a Tess array owned by this library. */
TessArray *tess_array_from_view(const void *data, int64_t len, int64_t elem_size, int32_t is_string) {
    TessArray *array = (TessArray *)malloc(sizeof(TessArray));
    if (array == NULL) {
        return NULL;
    }
    array->len = len < 0 ? 0 : len;
    array->data = tess_array_buf_new(array->len, elem_size, is_string);
    if (array->data != NULL && data != NULL && array->len > 0) {
        memcpy(array->data, data, (size_t)array->len * (size_t)elem_size);
    }
    return array;
}
#endif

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

/* M5: array copies share the buffer (O(1)); writers call
 * `tess_array_ensure_unique` first. `elem_size` is retained for ABI
 * compatibility with earlier codegen. */
TessArray *tess_array_clone(TessArray *source, int64_t elem_size) {
    (void)elem_size;
    if (source == NULL) {
        return NULL;
    }
    TessArray *copy = (TessArray *)malloc(sizeof(TessArray));
    if (copy == NULL) {
        fprintf(stderr, "panic[R1003]: out of memory\n");
        exit(1);
    }
    copy->len = source->len;
    copy->data = source->data;
    TessArrayBuf *buf = tess_array_buf_of(source->data);
    if (buf != NULL) {
        buf->rc += 1;
    }
    return copy;
}

/* Make `array->data` exclusively owned before a write. Shared buffers are
 * copied; `[String]` elements are retained by the new buffer. */
void tess_array_ensure_unique(TessArray *array, int64_t elem_size, int32_t is_string) {
    if (array == NULL || array->data == NULL) {
        return;
    }
    TessArrayBuf *buf = tess_array_buf_of(array->data);
    if (buf == NULL || buf->rc <= 1) {
        return;
    }
    int64_t len = array->len;
    void *copy = tess_array_buf_new(len, elem_size, is_string);
    if (copy == NULL) {
        return;
    }
    if (len > 0) {
        memcpy(copy, array->data, (size_t)(len * elem_size));
    }
    if (is_string) {
        TessStr **items = (TessStr **)copy;
        for (int64_t i = 0; i < len; i++) {
            tess_str_retain(items[i]);
        }
    }
    tess_array_buf_release(array->data, len);
    array->data = copy;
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
    TessStr **items = (TessStr **)tess_array_buf_new(tess_argc, sizeof(TessStr *), 1);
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

int32_t tess_fs_is_dir(const char *path_data, int64_t path_len) {
    char *path = tess_dup_path(path_data, path_len);
    if (path == NULL) {
        return 0;
    }
#ifdef _WIN32
    DWORD attrs = GetFileAttributesA(path);
    int result = (attrs != INVALID_FILE_ATTRIBUTES && (attrs & FILE_ATTRIBUTE_DIRECTORY)) ? 1 : 0;
#else
    struct stat info;
    int result = (stat(path, &info) == 0 && S_ISDIR(info.st_mode)) ? 1 : 0;
#endif
    free(path);
    return result;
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

/* -------------------------------------------------------------------------
 * M4: standard library primitives (CLI-oriented subset of §8).
 * ---------------------------------------------------------------------- */

static int64_t tess_exit_status(int status) {
#ifdef _WIN32
    return (int64_t)status;
#else
    if (status == -1) {
        return -1;
    }
    if (WIFEXITED(status)) {
        return (int64_t)WEXITSTATUS(status);
    }
    return -1;
#endif
}

static const char *tess_temp_dir(void) {
    const char *dir = getenv("TEMP");
    if (dir == NULL || dir[0] == '\0') {
        dir = getenv("TMP");
    }
    if (dir == NULL || dir[0] == '\0') {
        dir = getenv("TMPDIR");
    }
    if (dir == NULL || dir[0] == '\0') {
        dir = ".";
    }
    return dir;
}

static void tess_make_temp_paths(char *out_path, size_t out_cap, char *err_path,
                                 size_t err_cap) {
    static int counter = 0;
    int stamp = counter++;
    snprintf(out_path, out_cap, "%s/tess_cap_%ld_%d.out", tess_temp_dir(),
             (long)TESS_GETPID(), stamp);
    snprintf(err_path, err_cap, "%s/tess_cap_%ld_%d.err", tess_temp_dir(),
             (long)TESS_GETPID(), stamp);
}

/* Run `command` through the system shell, capturing stdout/stderr in temp
 * files. Returns 0 on success; the caller owns `*out_data`/`*err_data`. */
static int32_t tess_capture(const char *command, char **out_data, int64_t *out_len,
                            char **err_data, int64_t *err_len, int64_t *code) {
    char out_path[1024];
    char err_path[1024];
    tess_make_temp_paths(out_path, sizeof(out_path), err_path, sizeof(err_path));

    size_t command_len = strlen(command);
    size_t full_len = command_len + strlen(out_path) + strlen(err_path) + 16;
    char *full = (char *)malloc(full_len);
    if (full == NULL) {
        snprintf(tess_error_buffer, sizeof(tess_error_buffer), "out of memory");
        return -1;
    }
    snprintf(full, full_len, "%s > \"%s\" 2> \"%s\"", command, out_path, err_path);
    int status = system(full);
    free(full);

    *out_data = tess_fs_read_text(out_path, (int64_t)strlen(out_path), out_len);
    *err_data = tess_fs_read_text(err_path, (int64_t)strlen(err_path), err_len);
    remove(out_path);
    remove(err_path);
    if (*out_data == NULL) {
        *out_data = (char *)malloc(1);
        if (*out_data != NULL) {
            (*out_data)[0] = '\0';
            *out_len = 0;
        }
    }
    if (*err_data == NULL) {
        *err_data = (char *)malloc(1);
        if (*err_data != NULL) {
            (*err_data)[0] = '\0';
            *err_len = 0;
        }
    }
    if (code != NULL) {
        *code = tess_exit_status(status);
    }
    return 0;
}

static int32_t tess_append_text(char *buffer, size_t cap, size_t *used, const char *data,
                                int64_t len, int quote) {
    if (*used >= cap) {
        return 0;
    }
    if (*used > 0) {
        buffer[(*used)++] = ' ';
    }
    if (quote) {
        const char quote_char = (char)quote;
        buffer[(*used)++] = quote_char;
        for (int64_t i = 0; i < len; i++) {
            char ch = data[i];
            if (ch == quote_char) {
                if (*used + 4 >= cap) {
                    return 0;
                }
#ifdef _WIN32
                buffer[(*used)++] = '\\';
                buffer[(*used)++] = quote_char;
#else
                buffer[(*used)++] = '\'';
                buffer[(*used)++] = '\\';
                buffer[(*used)++] = '\'';
                buffer[(*used)++] = '\'';
#endif
            } else {
                if (*used + 1 >= cap) {
                    return 0;
                }
                buffer[(*used)++] = ch;
            }
        }
        if (*used + 1 >= cap) {
            return 0;
        }
        buffer[(*used)++] = quote_char;
    } else {
        for (int64_t i = 0; i < len; i++) {
            if (*used + 1 >= cap) {
                return 0;
            }
            buffer[(*used)++] = data[i];
        }
    }
    buffer[*used] = '\0';
    return 1;
}

TessStr *tess_cli_env(TessStr *name) {
    char *key = tess_dup_path(name == NULL ? NULL : name->data, name == NULL ? 0 : name->len);
    if (key == NULL) {
        return NULL;
    }
    const char *value = getenv(key);
    free(key);
    if (value == NULL) {
        return NULL;
    }
    return tess_str_new(value, (int64_t)strlen(value));
}

int32_t tess_fs_remove(const char *path_data, int64_t path_len) {
    char *path = tess_dup_path(path_data, path_len);
    if (path == NULL) {
        snprintf(tess_error_buffer, sizeof(tess_error_buffer), "out of memory");
        return -1;
    }
    if (remove(path) != 0) {
        tess_set_error("remove", path);
        free(path);
        return -1;
    }
    free(path);
    return 0;
}

static TessArray *tess_split_lines(const char *data, int64_t len) {
    TessArray *array = (TessArray *)malloc(sizeof(TessArray));
    if (array == NULL) {
        return NULL;
    }
    int64_t count = 0;
    for (int64_t i = 0; i < len; i++) {
        if (data[i] == '\n') {
            count++;
        }
    }
    if (len > 0 && data[len - 1] != '\n') {
        count++;
    }
    TessStr **items = (TessStr **)tess_array_buf_new(count, sizeof(TessStr *), 1);
    int64_t written = 0;
    int64_t start = 0;
    for (int64_t i = 0; i <= len; i++) {
        if (i == len || data[i] == '\n') {
            int64_t end = i;
            if (end > start && data[end - 1] == '\r') {
                end--;
            }
            if (end > start) {
                items[written++] = tess_str_new(data + start, end - start);
            }
            start = i + 1;
        }
    }
    array->len = written;
    array->data = items;
    return array;
}

TessArray *tess_fs_list_dir(const char *path_data, int64_t path_len) {
    char *path = tess_dup_path(path_data, path_len);
    if (path == NULL) {
        snprintf(tess_error_buffer, sizeof(tess_error_buffer), "out of memory");
        return NULL;
    }
    size_t cap = strlen(path) + 64;
    char *command = (char *)malloc(cap);
    if (command == NULL) {
        free(path);
        return NULL;
    }
#ifdef _WIN32
    snprintf(command, cap, "dir /b /a \"%s\"", path);
#else
    snprintf(command, cap, "ls -1 -- \"%s\"", path);
#endif
    char *out_data = NULL;
    char *err_data = NULL;
    int64_t out_len = 0;
    int64_t err_len = 0;
    int64_t code = -1;
    int32_t status = tess_capture(command, &out_data, &out_len, &err_data, &err_len, &code);
    free(command);
    if (status != 0) {
        free(path);
        return NULL;
    }
    if (code != 0) {
        snprintf(tess_error_buffer, sizeof(tess_error_buffer), "list_dir `%s` failed", path);
        free(out_data);
        free(err_data);
        free(path);
        return NULL;
    }
    TessArray *array = tess_split_lines(out_data, out_len);
    free(out_data);
    free(err_data);
    free(path);
    return array;
}

char *tess_io_read_line(int64_t *out_len) {
    size_t cap = 128;
    size_t len = 0;
    char *buffer = (char *)malloc(cap);
    if (buffer == NULL) {
        snprintf(tess_error_buffer, sizeof(tess_error_buffer), "out of memory");
        return NULL;
    }
    int ch = 0;
    int any = 0;
    while ((ch = fgetc(stdin)) != EOF && ch != '\n') {
        any = 1;
        if (len + 1 >= cap) {
            cap *= 2;
            char *grown = (char *)realloc(buffer, cap);
            if (grown == NULL) {
                free(buffer);
                snprintf(tess_error_buffer, sizeof(tess_error_buffer), "out of memory");
                return NULL;
            }
            buffer = grown;
        }
        buffer[len++] = (char)ch;
    }
    if (ch == EOF && !any) {
        free(buffer);
        snprintf(tess_error_buffer, sizeof(tess_error_buffer), "end of input");
        return NULL;
    }
    if (len > 0 && buffer[len - 1] == '\r') {
        len--;
    }
    if (out_len != NULL) {
        *out_len = (int64_t)len;
    }
    return buffer;
}

int64_t tess_io_std_handle(int32_t which) {
    return (int64_t)which;
}

int32_t tess_io_write(int64_t fd, TessStr *text) {
    FILE *stream = fd == 2 ? stderr : stdout;
    if (fd != 1 && fd != 2) {
        snprintf(tess_error_buffer, sizeof(tess_error_buffer), "stream is not writable");
        return -1;
    }
    if (text != NULL && text->len > 0) {
        fwrite(text->data, 1, (size_t)text->len, stream);
    }
    return 0;
}

int32_t tess_io_flush(int64_t fd) {
    if (fd == 2) {
        return fflush(stderr) == 0 ? 0 : -1;
    }
    if (fd == 1) {
        return fflush(stdout) == 0 ? 0 : -1;
    }
    return -1;
}

/* { int64_t code; TessStr *out; TessStr *err; } */
typedef struct TessProcessResult {
    int64_t code;
    TessStr *out;
    TessStr *err;
} TessProcessResult;

TessProcessResult *tess_process_run(const char *program_data, int64_t program_len,
                                    TessArray *args) {
    if (program_data == NULL || program_len <= 0) {
        snprintf(tess_error_buffer, sizeof(tess_error_buffer), "missing program");
        return NULL;
    }
    size_t cap = 8192;
    size_t used = 0;
    char *command = (char *)malloc(cap);
    if (command == NULL) {
        snprintf(tess_error_buffer, sizeof(tess_error_buffer), "out of memory");
        return NULL;
    }
    command[0] = '\0';
#ifdef _WIN32
    const int quote = '"';
    (void)tess_append_text(command, cap, &used, "call", 4, 0);
#else
    const int quote = '\'';
#endif
    if (!tess_append_text(command, cap, &used, program_data, program_len, quote)) {
        free(command);
        snprintf(tess_error_buffer, sizeof(tess_error_buffer), "command too long");
        return NULL;
    }
    if (args != NULL && args->data != NULL) {
        TessStr **items = (TessStr **)args->data;
        for (int64_t i = 0; i < args->len; i++) {
            TessStr *arg = items[i];
            if (arg == NULL) {
                continue;
            }
            if (!tess_append_text(command, cap, &used, arg->data, arg->len, quote)) {
                free(command);
                snprintf(tess_error_buffer, sizeof(tess_error_buffer), "command too long");
                return NULL;
            }
        }
    }
    char *out_data = NULL;
    char *err_data = NULL;
    int64_t out_len = 0;
    int64_t err_len = 0;
    int64_t code = -1;
    int32_t status = tess_capture(command, &out_data, &out_len, &err_data, &err_len, &code);
    free(command);
    if (status != 0) {
        return NULL;
    }
    TessProcessResult *result = (TessProcessResult *)malloc(sizeof(TessProcessResult));
    if (result == NULL) {
        free(out_data);
        free(err_data);
        snprintf(tess_error_buffer, sizeof(tess_error_buffer), "out of memory");
        return NULL;
    }
    result->code = code;
    result->out = tess_str_new(out_data == NULL ? "" : out_data, out_len);
    result->err = tess_str_new(err_data == NULL ? "" : err_data, err_len);
    free(out_data);
    free(err_data);
    return result;
}

static int tess_is_sep(char ch) {
    return ch == '/' || ch == '\\';
}

TessStr *tess_path_join(TessStr *a, TessStr *b) {
    int64_t alen = a == NULL ? 0 : a->len;
    int64_t blen = b == NULL ? 0 : b->len;
    int need_sep = alen > 0 && !tess_is_sep(a->data[alen - 1]);
    TessStr *out = tess_str_alloc(alen + blen + (need_sep ? 1 : 0));
    int64_t at = 0;
    if (alen > 0) {
        memcpy(out->data, a->data, (size_t)alen);
        at = alen;
    }
    if (need_sep) {
        out->data[at++] = '/';
    }
    if (blen > 0) {
        memcpy(out->data + at, b->data, (size_t)blen);
    }
    return out;
}

TessStr *tess_path_basename(TessStr *path) {
    if (path == NULL) {
        return tess_str_new(NULL, 0);
    }
    int64_t end = path->len;
    while (end > 1 && tess_is_sep(path->data[end - 1])) {
        end--;
    }
    int64_t start = end;
    while (start > 0 && !tess_is_sep(path->data[start - 1])) {
        start--;
    }
    return tess_str_new(path->data + start, end - start);
}

TessStr *tess_path_dirname(TessStr *path) {
    if (path == NULL || path->len == 0) {
        return tess_str_new(".", 1);
    }
    int64_t end = path->len;
    while (end > 1 && tess_is_sep(path->data[end - 1])) {
        end--;
    }
    while (end > 0 && !tess_is_sep(path->data[end - 1])) {
        end--;
    }
    while (end > 1 && tess_is_sep(path->data[end - 1])) {
        end--;
    }
    if (end == 0) {
        return tess_str_new(".", 1);
    }
    return tess_str_new(path->data, end);
}

TessStr *tess_path_extension(TessStr *path) {
    if (path == NULL) {
        return NULL;
    }
    int64_t end = path->len;
    while (end > 1 && tess_is_sep(path->data[end - 1])) {
        end--;
    }
    int64_t dot = -1;
    for (int64_t i = end; i > 0; i--) {
        char ch = path->data[i - 1];
        if (tess_is_sep(ch)) {
            break;
        }
        if (ch == '.') {
            dot = i - 1;
            break;
        }
    }
    if (dot < 0 || dot + 1 >= end) {
        return NULL;
    }
    return tess_str_new(path->data + dot + 1, end - dot - 1);
}

TessArray *tess_str_split(TessStr *text, TessStr *separator) {
    TessArray *array = (TessArray *)malloc(sizeof(TessArray));
    if (array == NULL) {
        return NULL;
    }
    int64_t text_len = text == NULL ? 0 : text->len;
    const char *data = text == NULL ? "" : text->data;
    int64_t sep_len = separator == NULL ? 0 : separator->len;
    const char *sep = separator == NULL ? "" : separator->data;
    if (sep_len == 0) {
        TessStr **items = (TessStr **)tess_array_buf_new(text_len, sizeof(TessStr *), 1);
        for (int64_t i = 0; i < text_len; i++) {
            items[i] = tess_str_new(data + i, 1);
        }
        array->len = text_len;
        array->data = items;
        return array;
    }
    int64_t count = 1;
    for (int64_t i = 0; i + sep_len <= text_len;) {
        if (memcmp(data + i, sep, (size_t)sep_len) == 0) {
            count++;
            i += sep_len;
        } else {
            i++;
        }
    }
    TessStr **items = (TessStr **)tess_array_buf_new(count, sizeof(TessStr *), 1);
    int64_t written = 0;
    int64_t start = 0;
    int64_t i = 0;
    while (i + sep_len <= text_len) {
        if (memcmp(data + i, sep, (size_t)sep_len) == 0) {
            items[written++] = tess_str_new(data + start, i - start);
            i += sep_len;
            start = i;
        } else {
            i++;
        }
    }
    items[written++] = tess_str_new(data + start, text_len - start);
    array->len = written;
    array->data = items;
    return array;
}

/* Split a UTF-8 string into an array of single-scalar strings (`String::chars`).
 * Invalid byte sequences degrade to one byte per element so callers never see
 * partial scalar values. Each element owns its own reference. */
TessArray *tess_str_chars(TessStr *text) {
    TessArray *array = (TessArray *)malloc(sizeof(TessArray));
    if (array == NULL) {
        fprintf(stderr, "panic[R1003]: out of memory\n");
        exit(1);
    }
    int64_t len = text == NULL ? 0 : text->len;
    const unsigned char *data = (const unsigned char *)(text == NULL ? "" : text->data);
    array->len = 0;
    if (len <= 0) {
        array->data = NULL;
        return array;
    }
    TessStr **items = (TessStr **)tess_array_buf_new(len, sizeof(TessStr *), 1);
    int64_t i = 0;
    int64_t count = 0;
    while (i < len) {
        unsigned char byte = data[i];
        int64_t step = 1;
        if ((byte & 0x80) == 0) {
            step = 1;
        } else if ((byte & 0xE0) == 0xC0) {
            step = 2;
        } else if ((byte & 0xF0) == 0xE0) {
            step = 3;
        } else if ((byte & 0xF8) == 0xF0) {
            step = 4;
        }
        if (i + step > len) {
            step = 1;
        } else {
            for (int64_t k = 1; k < step; k++) {
                if ((data[i + k] & 0xC0) != 0x80) {
                    step = 1;
                    break;
                }
            }
        }
        items[count++] = tess_str_new((const char *)data + i, step);
        i += step;
    }
    array->len = count;
    array->data = items;
    return array;
}

int32_t tess_str_parse_int(TessStr *text, int64_t *out_value) {
    if (text == NULL || text->len == 0) {
        return 0;
    }
    char *copy = (char *)malloc((size_t)text->len + 1);
    if (copy == NULL) {
        return 0;
    }
    memcpy(copy, text->data, (size_t)text->len);
    copy[text->len] = '\0';
    errno = 0;
    char *end = NULL;
    long long value = strtoll(copy, &end, 10);
    int ok = errno == 0 && end != copy && *end == '\0';
    free(copy);
    if (!ok) {
        return 0;
    }
    *out_value = (int64_t)value;
    return 1;
}

TessArray *tess_array_slice(TessArray *source, int64_t start, int64_t end,
                            int64_t elem_size, int32_t retain_strings) {
    TessArray *copy = (TessArray *)malloc(sizeof(TessArray));
    if (copy == NULL) {
        return NULL;
    }
    int64_t len = source == NULL ? 0 : source->len;
    if (start < 0) {
        start = 0;
    }
    if (end > len) {
        end = len;
    }
    if (end < start) {
        end = start;
    }
    int64_t count = end - start;
    copy->len = count;
    if (count <= 0 || source == NULL || source->data == NULL || elem_size <= 0) {
        copy->data = NULL;
        return copy;
    }
    copy->data = tess_array_buf_new(count, elem_size, retain_strings ? 1 : 0);
    memcpy(copy->data, (char *)source->data + start * elem_size, (size_t)(count * elem_size));
    if (retain_strings) {
        TessStr **items = (TessStr **)copy->data;
        for (int64_t i = 0; i < count; i++) {
            tess_str_retain(items[i]);
        }
    }
    return copy;
}

int32_t tess_array_contains_int(TessArray *array, int64_t value, int64_t elem_size) {
    if (array == NULL || array->data == NULL) {
        return 0;
    }
    for (int64_t i = 0; i < array->len; i++) {
        const char *element = (const char *)array->data + i * elem_size;
        int64_t loaded = 0;
        memcpy(&loaded, element, (size_t)elem_size);
        if (elem_size < 8) {
            int64_t shift = (8 - elem_size) * 8;
            loaded = (loaded << shift) >> shift;
        }
        if (loaded == value) {
            return 1;
        }
    }
    return 0;
}

int32_t tess_array_contains_str(TessArray *array, TessStr *value) {
    if (array == NULL || array->data == NULL) {
        return 0;
    }
    TessStr **items = (TessStr **)array->data;
    for (int64_t i = 0; i < array->len; i++) {
        if (tess_str_eq(items[i], value)) {
            return 1;
        }
    }
    return 0;
}

int32_t tess_array_contains_ptr(TessArray *array, void *value) {
    if (array == NULL || array->data == NULL) {
        return 0;
    }
    void **items = (void **)array->data;
    for (int64_t i = 0; i < array->len; i++) {
        if (items[i] == value) {
            return 1;
        }
    }
    return 0;
}

static int tess_sort_compare(const char *a, const char *b, int64_t elem_size, int32_t kind) {
    if (kind == 2) {
        TessStr *left = NULL;
        TessStr *right = NULL;
        memcpy(&left, a, sizeof(left));
        memcpy(&right, b, sizeof(right));
        return tess_str_cmp(left, right);
    }
    int64_t left = 0;
    int64_t right = 0;
    memcpy(&left, a, (size_t)elem_size);
    memcpy(&right, b, (size_t)elem_size);
    if (elem_size < 8) {
        int64_t shift = (8 - elem_size) * 8;
        if (kind == 0) {
            left = (left << shift) >> shift;
            right = (right << shift) >> shift;
        } else {
            uint64_t mask = (1ULL << (elem_size * 8)) - 1;
            left = (int64_t)((uint64_t)left & mask);
            right = (int64_t)((uint64_t)right & mask);
        }
    }
    if (left == right) {
        return 0;
    }
    return left < right ? -1 : 1;
}

void tess_array_sort(TessArray *array, int64_t elem_size, int32_t kind) {
    if (array == NULL || array->data == NULL || array->len < 2 || elem_size <= 0 ||
        elem_size > 8) {
        return;
    }
    char *data = (char *)array->data;
    char temp[8];
    for (int64_t i = 1; i < array->len; i++) {
        memcpy(temp, data + i * elem_size, (size_t)elem_size);
        int64_t j = i - 1;
        while (j >= 0 && tess_sort_compare(data + j * elem_size, temp, elem_size, kind) > 0) {
            memcpy(data + (j + 1) * elem_size, data + j * elem_size, (size_t)elem_size);
            j--;
        }
        memcpy(data + (j + 1) * elem_size, temp, (size_t)elem_size);
    }
}

/* ------------------------------------------------------------------------- */
/* M4/M7 toolchain: byte-oriented string helpers and process pipes for `tess  */
/* dap`. DAP frames are byte framed (Content-Length), so slicing must be      */
/* byte based rather than Unicode-scalar based.                              */
/* ------------------------------------------------------------------------- */

TessStr *tess_str_byte_slice(TessStr *text, int64_t start, int64_t end) {
    int64_t len = text == NULL ? 0 : text->len;
    if (start < 0) {
        start = 0;
    }
    if (end > len) {
        end = len;
    }
    if (end < start) {
        end = start;
    }
    return tess_str_new(text == NULL ? NULL : text->data + start, end - start);
}

int64_t tess_str_byte_find(TessStr *text, TessStr *needle) {
    if (text == NULL || needle == NULL || needle->len <= 0 || needle->len > text->len) {
        return -1;
    }
    int64_t limit = text->len - needle->len;
    for (int64_t i = 0; i <= limit; i++) {
        if (memcmp(text->data + i, needle->data, (size_t)needle->len) == 0) {
            return i;
        }
    }
    return -1;
}

typedef struct TessProc {
#ifdef _WIN32
    HANDLE process;
    HANDLE in_write;
    HANDLE out_read;
#else
    pid_t pid;
    int in_fd;
    int out_fd;
    int exited;
    int status;
#endif
} TessProc;

#ifdef _WIN32
static char *tess_dup_n(const char *data, int64_t len) {
    char *out = (char *)malloc((size_t)len + 1);
    if (out == NULL) {
        return NULL;
    }
    if (len > 0) {
        memcpy(out, data, (size_t)len);
    }
    out[len] = '\0';
    return out;
}
#endif

static void tess_binary_stdio(void) {
#ifdef _WIN32
    static int done = 0;
    if (!done) {
        _setmode(_fileno(stdin), _O_BINARY);
        _setmode(_fileno(stdout), _O_BINARY);
        done = 1;
    }
#endif
}

int64_t tess_proc_spawn(const char *program_data, int64_t program_len, TessArray *args) {
#ifdef _WIN32
    if (program_data == NULL || program_len <= 0) {
        snprintf(tess_error_buffer, sizeof(tess_error_buffer), "missing program");
        return 0;
    }
    tess_binary_stdio();
    size_t cap = 4096;
    size_t used = 0;
    char *command = (char *)malloc(cap);
    if (command == NULL) {
        snprintf(tess_error_buffer, sizeof(tess_error_buffer), "out of memory");
        return 0;
    }
    command[0] = '\0';
    if (!tess_append_text(command, cap, &used, program_data, program_len, '"')) {
        free(command);
        snprintf(tess_error_buffer, sizeof(tess_error_buffer), "command too long");
        return 0;
    }
    if (args != NULL && args->data != NULL) {
        TessStr **items = (TessStr **)args->data;
        for (int64_t i = 0; i < args->len; i++) {
            TessStr *arg = items[i];
            if (arg == NULL) {
                continue;
            }
            if (!tess_append_text(command, cap, &used, arg->data, arg->len, '"')) {
                free(command);
                snprintf(tess_error_buffer, sizeof(tess_error_buffer), "command too long");
                return 0;
            }
        }
    }
    command[used] = '\0';

    SECURITY_ATTRIBUTES attrs;
    memset(&attrs, 0, sizeof(attrs));
    attrs.nLength = sizeof(attrs);
    attrs.bInheritHandle = TRUE;
    HANDLE in_read = NULL, in_write = NULL, out_read = NULL, out_write = NULL;
    if (!CreatePipe(&in_read, &in_write, &attrs, 0)) {
        free(command);
        snprintf(tess_error_buffer, sizeof(tess_error_buffer), "cannot create stdin pipe");
        return 0;
    }
    if (!CreatePipe(&out_read, &out_write, &attrs, 0)) {
        CloseHandle(in_read);
        CloseHandle(in_write);
        free(command);
        snprintf(tess_error_buffer, sizeof(tess_error_buffer), "cannot create stdout pipe");
        return 0;
    }
    SetHandleInformation(in_write, HANDLE_FLAG_INHERIT, 0);
    SetHandleInformation(out_read, HANDLE_FLAG_INHERIT, 0);

    STARTUPINFOA startup;
    memset(&startup, 0, sizeof(startup));
    startup.cb = sizeof(startup);
    startup.dwFlags = STARTF_USESTDHANDLES;
    startup.hStdInput = in_read;
    startup.hStdOutput = out_write;
    startup.hStdError = GetStdHandle(STD_ERROR_HANDLE);
    PROCESS_INFORMATION info;
    memset(&info, 0, sizeof(info));
    if (!CreateProcessA(NULL, command, NULL, NULL, TRUE, 0, NULL, NULL, &startup, &info)) {
        CloseHandle(in_read);
        CloseHandle(in_write);
        CloseHandle(out_read);
        CloseHandle(out_write);
        free(command);
        snprintf(tess_error_buffer, sizeof(tess_error_buffer), "cannot start process");
        return 0;
    }
    CloseHandle(info.hThread);
    CloseHandle(in_read);
    CloseHandle(out_write);
    free(command);
    TessProc *proc = (TessProc *)malloc(sizeof(TessProc));
    if (proc == NULL) {
        TerminateProcess(info.hProcess, 1);
        CloseHandle(info.hProcess);
        CloseHandle(in_write);
        CloseHandle(out_read);
        return 0;
    }
    proc->process = info.hProcess;
    proc->in_write = in_write;
    proc->out_read = out_read;
    return (int64_t)(intptr_t)proc;
#else
    if (program_data == NULL || program_len <= 0) {
        snprintf(tess_error_buffer, sizeof(tess_error_buffer), "missing program");
        return 0;
    }
    int in_pipe[2];
    int out_pipe[2];
    if (pipe(in_pipe) != 0) {
        snprintf(tess_error_buffer, sizeof(tess_error_buffer), "cannot create stdin pipe");
        return 0;
    }
    if (pipe(out_pipe) != 0) {
        close(in_pipe[0]);
        close(in_pipe[1]);
        snprintf(tess_error_buffer, sizeof(tess_error_buffer), "cannot create stdout pipe");
        return 0;
    }
    char *program = tess_dup_n(program_data, program_len);
    if (program == NULL) {
        close(in_pipe[0]);
        close(in_pipe[1]);
        close(out_pipe[0]);
        close(out_pipe[1]);
        return 0;
    }
    int64_t arg_count = args == NULL ? 0 : args->len;
    char **argv = (char **)calloc((size_t)arg_count + 2, sizeof(char *));
    if (argv == NULL) {
        free(program);
        close(in_pipe[0]);
        close(in_pipe[1]);
        close(out_pipe[0]);
        close(out_pipe[1]);
        return 0;
    }
    argv[0] = program;
    for (int64_t i = 0; i < arg_count; i++) {
        TessStr *arg = ((TessStr **)args->data)[i];
        argv[i + 1] = tess_dup_n(arg == NULL ? "" : arg->data, arg == NULL ? 0 : arg->len);
    }
    pid_t pid = fork();
    if (pid == 0) {
        dup2(in_pipe[0], 0);
        dup2(out_pipe[1], 1);
        close(in_pipe[0]);
        close(in_pipe[1]);
        close(out_pipe[0]);
        close(out_pipe[1]);
        execvp(program, argv);
        _exit(127);
    }
    close(in_pipe[0]);
    close(out_pipe[1]);
    free(program);
    for (int64_t i = 0; i < arg_count; i++) {
        free(argv[i + 1]);
    }
    free(argv);
    if (pid < 0) {
        close(in_pipe[1]);
        close(out_pipe[0]);
        snprintf(tess_error_buffer, sizeof(tess_error_buffer), "cannot start process");
        return 0;
    }
    TessProc *proc = (TessProc *)malloc(sizeof(TessProc));
    if (proc == NULL) {
        close(in_pipe[1]);
        close(out_pipe[0]);
        return 0;
    }
    proc->pid = pid;
    proc->in_fd = in_pipe[1];
    proc->out_fd = out_pipe[0];
    proc->exited = 0;
    proc->status = 0;
    return (int64_t)(intptr_t)proc;
#endif
}

TessStr *tess_proc_read_chunk(int64_t handle, int64_t max, int64_t *out_len) {
    TessProc *proc = (TessProc *)(intptr_t)handle;
    if (out_len != NULL) {
        *out_len = 0;
    }
    if (proc == NULL) {
        return tess_str_new(NULL, 0);
    }
    if (max <= 0 || max > 65536) {
        max = 65536;
    }
    char *buffer = (char *)malloc((size_t)max);
    if (buffer == NULL) {
        return tess_str_new(NULL, 0);
    }
    int64_t got = 0;
#ifdef _WIN32
    DWORD read_bytes = 0;
    if (ReadFile(proc->out_read, buffer, (DWORD)max, &read_bytes, NULL)) {
        got = (int64_t)read_bytes;
    }
#else
    ssize_t read_bytes;
    do {
        read_bytes = read(proc->out_fd, buffer, (size_t)max);
    } while (read_bytes < 0 && errno == EINTR);
    if (read_bytes > 0) {
        got = (int64_t)read_bytes;
    }
#endif
    TessStr *result = tess_str_new(buffer, got);
    free(buffer);
    if (out_len != NULL) {
        *out_len = got;
    }
    return result;
}

int32_t tess_proc_write_str(int64_t handle, TessStr *data) {
    TessProc *proc = (TessProc *)(intptr_t)handle;
    if (proc == NULL || data == NULL || data->len <= 0) {
        return 0;
    }
    int64_t written = 0;
#ifdef _WIN32
    while (written < data->len) {
        DWORD chunk = 0;
        if (!WriteFile(proc->in_write, data->data + written,
                       (DWORD)(data->len - written), &chunk, NULL)) {
            return -1;
        }
        if (chunk == 0) {
            return -1;
        }
        written += (int64_t)chunk;
    }
#else
    while (written < data->len) {
        ssize_t chunk = write(proc->in_fd, data->data + written,
                              (size_t)(data->len - written));
        if (chunk < 0) {
            if (errno == EINTR) {
                continue;
            }
            return -1;
        }
        written += (int64_t)chunk;
    }
#endif
    return 0;
}

void tess_proc_close_stdin(int64_t handle) {
    TessProc *proc = (TessProc *)(intptr_t)handle;
    if (proc == NULL) {
        return;
    }
#ifdef _WIN32
    if (proc->in_write != NULL) {
        CloseHandle(proc->in_write);
        proc->in_write = NULL;
    }
#else
    if (proc->in_fd >= 0) {
        close(proc->in_fd);
        proc->in_fd = -1;
    }
#endif
}

int32_t tess_stdio_poll(int64_t handle, int32_t timeout_ms) {
    TessProc *proc = (TessProc *)(intptr_t)handle;
    if (proc == NULL) {
        return 0;
    }
    tess_binary_stdio();
    int mask = 0;
#ifdef _WIN32
    HANDLE stdin_handle = GetStdHandle(STD_INPUT_HANDLE);
    DWORD timeout = timeout_ms < 0 ? 0 : (DWORD)timeout_ms;
    DWORD result = WaitForSingleObject(proc->process, timeout);
    if (result == WAIT_OBJECT_0) {
        mask |= 4;
    }
    /* Anonymous pipe handles are not waitable objects; poll the pipe. */
    DWORD available = 0;
    if (PeekNamedPipe(proc->out_read, NULL, 0, NULL, &available, NULL)) {
        if (available > 0) {
            mask |= 2;
        }
    } else {
        mask |= 2;
    }
    DWORD stdin_type = GetFileType(stdin_handle);
    if (stdin_type == FILE_TYPE_DISK || stdin_type == FILE_TYPE_CHAR) {
        if (stdin_type == FILE_TYPE_DISK
            || WaitForSingleObject(stdin_handle, 0) == WAIT_OBJECT_0) {
            mask |= 1;
        }
    } else if (stdin_type == FILE_TYPE_PIPE) {
        DWORD available = 0;
        if (PeekNamedPipe(stdin_handle, NULL, 0, NULL, &available, NULL)) {
            if (available > 0) {
                mask |= 1;
            }
        } else {
            /* Broken pipe: report readable so the next read yields EOF. */
            mask |= 1;
        }
    }
#else
    fd_set readfds;
    FD_ZERO(&readfds);
    FD_SET(0, &readfds);
    FD_SET(proc->out_fd, &readfds);
    int max_fd = proc->out_fd > 0 ? proc->out_fd : 0;
    struct timeval timeout;
    timeout.tv_sec = timeout_ms / 1000;
    timeout.tv_usec = (timeout_ms % 1000) * 1000;
    int ready = select(max_fd + 1, &readfds, NULL, NULL,
                       timeout_ms < 0 ? NULL : &timeout);
    if (ready > 0) {
        if (FD_ISSET(0, &readfds)) {
            mask |= 1;
        }
        if (FD_ISSET(proc->out_fd, &readfds)) {
            mask |= 2;
        }
    }
    if (!proc->exited) {
        int status = 0;
        pid_t waited = waitpid(proc->pid, &status, WNOHANG);
        if (waited == proc->pid) {
            proc->exited = 1;
            proc->status = status;
        }
    }
    if (proc->exited) {
        mask |= 4;
    }
#endif
    return mask;
}

TessStr *tess_stdin_read_chunk(int64_t max, int64_t *out_len) {
    tess_binary_stdio();
    if (out_len != NULL) {
        *out_len = 0;
    }
    if (max <= 0 || max > 65536) {
        max = 65536;
    }
    char *buffer = (char *)malloc((size_t)max);
    if (buffer == NULL) {
        return tess_str_new(NULL, 0);
    }
    int64_t got = 0;
#ifdef _WIN32
    DWORD read_bytes = 0;
    HANDLE stdin_handle = GetStdHandle(STD_INPUT_HANDLE);
    if (ReadFile(stdin_handle, buffer, (DWORD)max, &read_bytes, NULL)) {
        got = (int64_t)read_bytes;
    } else {
        DWORD mode = 0;
        if (GetConsoleMode(stdin_handle, &mode) && ReadConsoleA(stdin_handle, buffer,
                (DWORD)max, &read_bytes, NULL)) {
            got = (int64_t)read_bytes;
        }
    }
#else
    ssize_t read_bytes;
    do {
        read_bytes = read(0, buffer, (size_t)max);
    } while (read_bytes < 0 && errno == EINTR);
    if (read_bytes > 0) {
        got = (int64_t)read_bytes;
    }
#endif
    TessStr *result = tess_str_new(buffer, got);
    free(buffer);
    if (out_len != NULL) {
        *out_len = got;
    }
    return result;
}

int32_t tess_stdout_write_str(TessStr *data) {
    tess_binary_stdio();
    if (data == NULL || data->len <= 0) {
        return 0;
    }
    if (fwrite(data->data, 1, (size_t)data->len, stdout) != (size_t)data->len) {
        return -1;
    }
    fflush(stdout);
    return 0;
}

int64_t tess_proc_wait(int64_t handle) {
    TessProc *proc = (TessProc *)(intptr_t)handle;
    if (proc == NULL) {
        return 1;
    }
    int64_t code = 1;
#ifdef _WIN32
    WaitForSingleObject(proc->process, INFINITE);
    DWORD status = 1;
    GetExitCodeProcess(proc->process, &status);
    code = (int64_t)status;
    if (proc->in_write != NULL) {
        CloseHandle(proc->in_write);
    }
    if (proc->out_read != NULL) {
        CloseHandle(proc->out_read);
    }
    CloseHandle(proc->process);
#else
    int status = 0;
    if (proc->exited) {
        status = proc->status;
    } else {
        waitpid(proc->pid, &status, 0);
    }
    if (WIFEXITED(status)) {
        code = WEXITSTATUS(status);
    }
    if (proc->in_fd >= 0) {
        close(proc->in_fd);
    }
    if (proc->out_fd >= 0) {
        close(proc->out_fd);
    }
#endif
    free(proc);
    return code;
}
