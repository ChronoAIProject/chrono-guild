// One Wasm instance owns a single QuickJS runtime for one replay.
// Status, diagnostics, counts and complete log lines survive a guest trap.
#include <stdint.h>
#include <malloc.h>
#include "quickjs.h"

enum { MEMORY = 1, DEPTH, INVALID_JSON, INVALID_REQUEST, UNCAUGHT, PRELUDE, REQUEST_LIMIT, SYNTAX };
static struct {
    volatile uint32_t status;
    uint32_t line, column, name_len, answer, issued;
    uint64_t full_bytes;
    uint32_t log_len;
    char log[1024];
    char data[1048576 + 1];
} frame;
_Static_assert(offsetof(typeof(frame), data) == 1060, "host buffer layout");
typedef struct {
    int line, column;
} Location;
static int in_prelude;
// A job keeps its registration site separately from the exception it
// propagates. Catching the exception clears only the latter.
static Location location, job_site;
static Location caller(JSContext *ctx);

// Both forms of finally keep the failure with their own continuation.
// Only normal completion restores it. A cleanup suspended during loading
// can resume in the body, where the program's call is the relevant site.
enum { SAVED_SITE = 3 };
static void save_site(JSContext *ctx, JSValue *slots) {
    slots[0] = JS_NewInt32(ctx, location.line);
    slots[1] = JS_NewInt32(ctx, location.column);
    slots[2] = JS_NewBool(ctx, in_prelude);
    location = (Location){0};
}

static void restore_site(JSContext *ctx, JSValueConst *slots) {
    location = (Location){JS_VALUE_GET_INT(slots[0]), JS_VALUE_GET_INT(slots[1])};
    if (location.line && JS_VALUE_GET_BOOL(slots[2]) != in_prelude)
        location = caller(ctx);
}

static _Noreturn void fail(int status) {
    frame.status = status;
    __builtin_trap();
}

// The pinned source includes the private class tags and location tables.
// This guest never links the command-line utilities or a module loader.
#include "quickjs.c"

// Resolve the bytecode position without consulting a script's error.stack.
static JSAtom user_file;
static Location caller(JSContext *ctx) {
    for (JSStackFrame *sf = ctx->rt->current_stack_frame; sf; sf = sf->prev_frame) {
        JSObject *p = JS_VALUE_GET_OBJ(sf->cur_func);
        if (!js_class_has_bytecode(p->class_id)) continue;
        JSFunctionBytecode *b = p->u.func.function_bytecode;
        if (!b->has_debug || (!in_prelude && b->debug.filename != user_file)) continue;
        Location pos;
        pos.line = find_line_num(ctx, b, sf->cur_pc - b->byte_code_buf - 1, &pos.column);
        return pos;
    }
    return job_site;
}

static JSRuntime *runtime;
static JSContext *context;
static JSValue main_result;
static uint32_t output_limit, request_limit;
static struct {
    JSValue callbacks[2], rejection;
    int rejected;
    Location origin;
    const char *name;
    char *arguments;
    size_t name_len, len;
} pending[50];
static unsigned emitted, answered;
static uint32_t log_bytes, log_lines, lines, starts[16];
static int truncated;

// Serialize only plain JSON data. No getters, toJSON calls or user callbacks
// may run while taking a snapshot of a request or final value. An undefined
// value follows JSON.stringify: a field is left out, a list element is null.
static char encoded[262144];
static size_t used, capacity;
static uint64_t total;
static JSValue ancestors[64];
enum Destination { REQUEST, RESULT, LOG };
static enum Destination destination;

static void begin(enum Destination dest, uint32_t limit) {
    destination = dest;
    capacity = limit;
    total = used = 0;
}

// The result writer counts and validates the entire value under guest fuel.
// It retains only the first capacity bytes. The host trims a split character.
static int append(const char *bytes, size_t size) {
    total += size;
    if (size > capacity - used) {
        if (destination != RESULT) return 0;
        size = capacity - used;
    }
    memcpy(encoded + used, bytes, size);
    used += size;
    return 1;
}

// Stream even a rope of strings without allocating a second copy of it.
static int quote(JSValue value) {
    if (!append("\"", 1)) return 0;
    if (destination != RESULT && string_rope_get_len(value) > capacity - used)
        return 0;
    JSStringRopeIter it;
    string_rope_iter_init(&it, value);
    JSString *part;
    unsigned high = 0;
    while ((part = string_rope_iter_next(&it))) {
        for (unsigned i = 0; i < part->len;) {
            if (!part->is_wide_char && !high) {
                unsigned start = i;
                while (i < part->len) {
                    uint8_t c = part->u.str8[i];
                    if (c < 32 || c >= 128 || c == '"' || c == '\\') break;
                    i++;
                }
                if (i > start && !append((char *)part->u.str8 + start, i - start)) return 0;
                if (i == part->len) break;
            }
            unsigned c = string_get(part, i++);
            if (high) {
                if (!is_lo_surrogate(c)) return 0;
                c = from_surrogate(high, c);
                high = 0;
            } else if (is_hi_surrogate(c)) {
                high = c;
                continue;
            } else if (is_lo_surrogate(c)) {
                return 0;
            }
            if (c == '"' || c == '\\') {
                char seq[] = {'\\', c};
                if (!append(seq, 2)) return 0;
            } else if (c < 32) {
                static const char controls[] = "\b\t\n\f\r";
                const char *escape = strchr(controls, c);
                if (c && escape) {
                    char seq[] = {'\\', "btnfr"[escape - controls]};
                    if (!append(seq, 2)) return 0;
                } else {
                    const char *hex = "0123456789abcdef";
                    char seq[] = {'\\', 'u', '0', '0', hex[c >> 4], hex[c & 15]};
                    if (!append(seq, sizeof(seq))) return 0;
                }
            } else {
                uint8_t seq[UTF8_CHAR_LEN_MAX];
                int len = unicode_to_utf8(seq, c);
                if (!append((char *)seq, len)) return 0;
            }
        }
    }
    return !high && append("\"", 1);
}

static int encode(JSValue value, unsigned depth) {
    if (JS_IsString(value)) return quote(value);
    if (JS_IsNumber(value) || JS_IsNull(value) || JS_IsBool(value)) {
        if (JS_IsNumber(value)) {
            double n;
            if (JS_ToFloat64(context, &n, value) || !isfinite(n) || fabs(n) > 9007199254740991.0)
                return 0;
        }
        size_t len;
        const char *s = JS_ToCStringLen(context, &len, value);
        if (!s) return 0;
        int ok = append(s, len);
        JS_FreeCString(context, s);
        return ok;
    }
    if (!JS_IsObject(value)) return 0;
    JSClassID id = JS_GetClassID(value);
    if (id != JS_CLASS_OBJECT && id != JS_CLASS_ARRAY) return 0;
    for (unsigned i = 0; i < depth; ++i)
        if (JS_StrictEq(context, value, ancestors[i])) return 0;
    if (depth == countof(ancestors)) {
        if (destination == RESULT) fail(DEPTH);
        return 0;
    }
    ancestors[depth] = value;
    int array = id == JS_CLASS_ARRAY;
    if (!append(array ? "[" : "{", 1)) return 0;
    JSPropertyEnum *keys = NULL;
    uint32_t count;
    if (array) {
        if (js_get_length32(context, &count, value)) return 0;
    } else {
        // Don't allocate an unbounded list of keys for a log line.
        if (destination == LOG && JS_VALUE_GET_OBJ(value)->shape->prop_count > capacity) return 0;
        if (JS_GetOwnPropertyNames(context, &keys, &count, value,
                                   JS_GPN_ENUM_ONLY | JS_GPN_STRING_MASK | JS_GPN_SYMBOL_MASK))
            return 0;
    }
    int ok = 1, written = 0;
    for (uint32_t i = 0; ok && i < count; ++i) {
        JSAtom key = array ? JS_NewAtomUInt32(context, i) : keys[i].atom;
        JSPropertyDescriptor desc;
        int found = JS_GetOwnProperty(context, &desc, value, key);
        int empty = !found || (found == 1 && !(desc.flags & JS_PROP_GETSET) && JS_IsUndefined(desc.value));
        ok = found >= 0 && (found || array);
        if (ok && !array) {
            // A symbol is no field name, whatever its value is.
            JSValue name = JS_AtomToValue(context, key);
            ok = JS_IsString(name) &&
                 (empty || ((!written || append(",", 1)) && quote(name) && append(":", 1)));
            JS_FreeValue(context, name);
        } else if (ok) {
            ok = !written || append(",", 1);
        }
        if (ok && (array || !empty)) {
            written = 1;
            ok = empty ? append("null", 4) : !(desc.flags & JS_PROP_GETSET) && encode(desc.value, depth + 1);
        }
        if (found == 1) js_free_desc(context, &desc);
        if (array) JS_FreeAtom(context, key);
    }
    if (keys) JS_FreePropertyEnum(context, keys, count);
    return ok && append(array ? "]" : "}", 1);
}

static JSValue log_line(JSContext *ctx, JSValueConst self, int argc, JSValueConst *argv) {
    if (truncated || !log_lines || !log_bytes) return JS_UNDEFINED;
    if (lines < log_lines) {
        begin(LOG, log_bytes - frame.log_len);
        int ok = 1;
        for (int i = 0; ok && i < argc; ++i)
            ok = (!i || append(" ", 1)) && encode(JS_IsUndefined(argv[i]) ? JS_NULL : argv[i], 0);
        if (ok && append("\n", 1)) {
            starts[lines++] = frame.log_len;
            memcpy(frame.log + frame.log_len, encoded, used);
            frame.log_len += used;
            return JS_UNDEFINED;
        }
    }
    // Only make room for the marker once we actually need it.
    static const char marker[] = "[truncated]\n";
    const size_t size = sizeof(marker) - 1;
    truncated = 1;
    if (log_bytes >= size) {
        while (lines && (lines == log_lines || frame.log_len + size > log_bytes))
            frame.log_len = starts[--lines];
        memcpy(frame.log + frame.log_len, marker, size);
        frame.log_len += size;
    }
    return JS_UNDEFINED;
}

static JSValue request(JSContext *ctx, JSValueConst self, int argc, JSValueConst *argv) {
    if (in_prelude)
        return JS_ThrowTypeError(ctx, "request during prelude");
    if (frame.issued == countof(pending))
        fail(REQUEST_LIMIT);
    if (argc != 2 || !JS_IsString(argv[0]) || !string_rope_get_len(argv[0]) ||
        string_rope_get_len(argv[0]) > request_limit)
        fail(INVALID_REQUEST);
    unsigned i = frame.issued;
    pending[i].origin = caller(ctx);
    pending[i].name = JS_ToCStringLen(ctx, &pending[i].name_len, argv[0]);
    if (!pending[i].name || pending[i].name_len > request_limit)
        fail(INVALID_REQUEST);
    // QuickJS preserves unmatched UTF-16 surrogates when converting to
    // a C string. Such a name would not be valid UTF-8 on the host.
    const uint8_t *name = (const uint8_t *)pending[i].name;
    for (size_t j = 0; j + 1 < pending[i].name_len; j++)
        if (name[j] == 0xed && name[j + 1] >= 0xa0) fail(INVALID_REQUEST);
    begin(REQUEST, request_limit);
    if (!encode(argv[1], 0)) fail(INVALID_REQUEST);
    pending[i].arguments = js_malloc(ctx, used);
    if (!pending[i].arguments) fail(MEMORY);
    memcpy(pending[i].arguments, encoded, used);
    pending[i].len = used;
    JSValue promise = JS_NewPromiseCapability(ctx, pending[i].callbacks);
    if (JS_IsException(promise)) fail(MEMORY);
    frame.issued++;
    return promise;
}

typedef struct Rejection {
    JSValue promise;
    Location origin;
    struct Rejection *next;
} Rejection;
static Rejection *unhandled;

static void rejected(JSContext *ctx, JSValueConst promise, JSValueConst reason,
                     JS_BOOL handled, void *opaque) {
    if (!handled) {
        Rejection *item = js_malloc(ctx, sizeof(*item));
        if (!item) fail(MEMORY);
        JSPromiseData *data = JS_GetOpaque(promise, JS_CLASS_PROMISE);
        item->origin = data->rejection;
        item->promise = JS_DupValue(ctx, promise);
        item->next = unhandled;
        unhandled = item;
    } else {
        for (Rejection **p = &unhandled; *p; p = &(*p)->next) {
            Rejection *item = *p;
            if (JS_StrictEq(ctx, item->promise, promise)) {
                *p = item->next;
                JS_FreeValue(ctx, item->promise);
                js_free(ctx, item);
                break;
            }
        }
    }
}

static _Noreturn void exception(JSValue reason, int kind) {
    if (JS_IsException(reason))
        reason = JS_GetException(context);
    Location origin = location;
    // Retain the actual rejection values. Two equal-looking objects may
    // come from different requests. A new exception has no answer number.
    for (unsigned i = 0; i < frame.issued; ++i) {
        if (pending[i].rejected && JS_SameValue(context, pending[i].rejection, reason)) {
            frame.answer = i + 1;
            break;
        }
    }
    frame.line = origin.line;
    frame.column = origin.column;
    size_t len = 0;
    const char *message = JS_ToCStringLen(context, &len, reason);
    if (!message) {
        message = "exception";
        len = 9;
    }
    if (len > 500) len = 500;
    memcpy(frame.data, message, len);
    frame.name_len = len;
    fail(in_prelude ? PRELUDE : kind);
}

static void drain(void) {
    JSContext *ctx;
    while (JS_IsJobPending(runtime))
        if (JS_ExecutePendingJob(runtime, &ctx) < 0)
            exception(JS_EXCEPTION, UNCAUGHT);
}

uint32_t buffer(void) {
    return (uint32_t)&frame;
}

static JSValue parse(uint32_t len) {
    frame.data[len] = 0;
    JSValue value = JS_ParseJSON(context, frame.data, len, "data");
    if (JS_IsException(value)) fail(INVALID_JSON);
    return value;
}

void init(uint32_t len, uint32_t heap, uint32_t output, uint32_t args,
          uint32_t max_lines, uint32_t max_bytes) {
    log_lines = max_lines;
    log_bytes = max_bytes;
    runtime = JS_NewRuntime();
    if (!runtime) fail(MEMORY);
    JS_SetMemoryLimit(runtime, heap);
    JS_SetMaxStackSize(runtime, 128 * 1024);
    JS_SetHostPromiseRejectionTracker(runtime, rejected, NULL);
    context = JS_NewContextRaw(runtime);
    if (!context || JS_AddIntrinsicBaseObjects(context) || JS_AddIntrinsicEval(context) ||
        JS_AddIntrinsicStringNormalize(context) || JS_AddIntrinsicRegExp(context) ||
        JS_AddIntrinsicJSON(context) || JS_AddIntrinsicProxy(context) ||
        JS_AddIntrinsicMapSet(context) || JS_AddIntrinsicTypedArrays(context) ||
        JS_AddIntrinsicPromise(context))
        fail(MEMORY);
    output_limit = output;
    request_limit = args;
    user_file = JS_NewAtom(context, "user.js");
    JSValue global = JS_GetGlobalObject(context);
    JS_DefinePropertyValueStr(context, global, "request", JS_NewCFunction(context, request, "request", 2), 0);
    JS_DefinePropertyValueStr(context, global, "input", parse(len), 0);
    JSValue console = JS_NewObjectProto(context, JS_NULL);
    JS_DefinePropertyValueStr(context, console, "log", JS_NewCFunction(context, log_line, "log", 0), JS_PROP_ENUMERABLE);
    JS_DefinePropertyValueStr(context, global, "console", console, 0);
    JS_FreeValue(context, global);
}

void evaluate(int part, uint32_t len) {
    JSValue global = JS_GetGlobalObject(context);
    // Install bindings before the realm freezes them.
    if (part == 3) {
        JS_DefinePropertyValueStr(context, global, "bindings", parse(len), JS_PROP_CONFIGURABLE);
        JS_FreeValue(context, global);
        return;
    }
    if (part == 2) {
        JSAtom key = JS_NewAtom(context, "bindings");
        if (JS_DeleteProperty(context, global, key, JS_PROP_THROW) <= 0)
            exception(JS_EXCEPTION, PRELUDE);
        JS_FreeAtom(context, key);
    }
    JS_FreeValue(context, global);
    in_prelude = part != 2;
    const char *file = part == 0 ? "realm.js" : in_prelude ? "prelude.js" : "user.js";
    job_site = (Location){1, 1};
    location = (Location){0};
    frame.data[len] = 0;
    int flags = JS_EVAL_TYPE_GLOBAL | JS_EVAL_FLAG_STRICT;
    if (!in_prelude) flags |= JS_EVAL_FLAG_ASYNC;
    JSValue program = JS_Eval(context, frame.data, len, file, flags | JS_EVAL_FLAG_COMPILE_ONLY);
    if (JS_IsException(program)) exception(program, SYNTAX);
    JSValue value = JS_EvalFunctionInternal(context, program, JS_UNDEFINED, NULL, NULL);
    if (JS_IsException(value)) exception(value, UNCAUGHT);
    drain();
    if (in_prelude) {
        if (unhandled) {
            location = unhandled->origin;
            exception(JS_PromiseResult(context, unhandled->promise), UNCAUGHT);
        }
        if (JS_PromiseState(context, value) == JS_PROMISE_PENDING)
            exception(JS_ThrowTypeError(context, "prelude did not settle"), PRELUDE);
        JS_FreeValue(context, value);
    } else {
        main_result = value;
    }
}

void answer(uint32_t number, int reject, uint32_t len) {
    unsigned i = number - 1;
    answered++;
    location = (Location){0};
    job_site = pending[i].origin;
    JSValue result = parse(len);
    if (reject) {
        pending[i].rejection = JS_DupValue(context, result);
        pending[i].rejected = 1;
    }
    JSValue done = JS_Call(context, pending[i].callbacks[reject], JS_UNDEFINED, 1, &result);
    JS_FreeValue(context, result);
    JS_FreeValue(context, pending[i].callbacks[0]);
    JS_FreeValue(context, pending[i].callbacks[1]);
    if (JS_IsException(done)) exception(done, UNCAUGHT);
    JS_FreeValue(context, done);
    drain();
}

// A nonzero name length denotes a request. -1 means idle and -2 means
// the body finished while requests were still outstanding.
int poll(void) {
    int state = JS_PromiseState(context, main_result);
    // A synchronous iterator can leave a rejected promise behind when
    // closing. The body's own failure takes precedence over detached jobs.
    if (state == JS_PROMISE_REJECTED) {
        JSPromiseData *body = JS_GetOpaque(main_result, JS_CLASS_PROMISE);
        location = body->rejection;
        exception(body->promise_result, UNCAUGHT);
    }
    // An outstanding answer can still resume the body or its cleanup.
    if (unhandled && (state != JS_PROMISE_PENDING || answered == frame.issued)) {
        location = unhandled->origin;
        exception(JS_PromiseResult(context, unhandled->promise), UNCAUGHT);
    }
    if (state == JS_PROMISE_PENDING) {
        if (emitted == frame.issued) return -1;
        unsigned i = emitted++;
        frame.name_len = pending[i].name_len;
        memcpy(frame.data, pending[i].name, frame.name_len);
        memcpy(frame.data + frame.name_len, pending[i].arguments, pending[i].len);
        JS_FreeCString(context, pending[i].name);
        js_free(context, pending[i].arguments);
        return frame.name_len + pending[i].len;
    }
    JSValue result = state < 0 ? main_result : JS_PromiseResult(context, main_result);
    if (answered != frame.issued) return -2;
    begin(RESULT, output_limit);
    if (!encode(JS_IsUndefined(result) ? JS_NULL : result, 0)) fail(INVALID_JSON);
    frame.full_bytes = total;
    frame.name_len = 0;
    memcpy(frame.data, encoded, used);
    return used;
}
