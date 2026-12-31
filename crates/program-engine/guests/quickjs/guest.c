// One Wasm instance owns a single QuickJS runtime for one replay.
// The first four words of the transfer buffer carry status and diagnostics.
#include <stdint.h>
#include <malloc.h>
#include "quickjs.h"

enum { MEMORY = 1, DEPTH, INVALID_JSON, TOO_LARGE, PROGRAM, PRELUDE, REQUEST_LIMIT };
static struct {
    volatile uint32_t status;
    uint32_t line, column, name_len;
    char data[1048576 + 1];
} frame;
typedef struct {
    int line, column;
    JSAtom file;
} Location;
static Location location;
static Location caller(JSContext *ctx);

static _Noreturn void fail(int status) {
    frame.status = status;
    __builtin_trap();
}

// The pinned source includes the private class tags and location tables.
// This guest never links the command-line utilities or a module loader.
#include "quickjs.c"

// Resolve the bytecode position without consulting a script's error.stack.
static Location caller(JSContext *ctx) {
    for (JSStackFrame *sf = ctx->rt->current_stack_frame; sf; sf = sf->prev_frame) {
        JSObject *p = JS_VALUE_GET_OBJ(sf->cur_func);
        if (!js_class_has_bytecode(p->class_id)) continue;
        JSFunctionBytecode *b = p->u.func.function_bytecode;
        if (!b->has_debug) continue;
        Location pos = { .file = b->debug.filename };
        pos.line = find_line_num(ctx, b, sf->cur_pc - b->byte_code_buf - 1, &pos.column);
        return pos;
    }
    return location;
}

static JSRuntime *runtime;
static JSContext *context;
static JSValue main_result;
static JSAtom prelude_file;
static uint32_t output_limit, request_limit;
static int in_prelude;
static struct {
    JSValue callbacks[2];
    Location origin;
    const char *name;
    char *arguments;
    size_t name_len, len;
} pending[50];
static unsigned issued, emitted;

// Serialize only plain JSON data. No getters, toJSON calls, implicit nulls or
// user callbacks may run while taking a snapshot of a request or final value.
static char encoded[262144];
static size_t used, capacity;
static JSValue ancestors[64];

static void append(const char *bytes, size_t size) {
    if (size > capacity - used)
        fail(TOO_LARGE);
    memcpy(encoded + used, bytes, size);
    used += size;
}

static void quote(JSValue value) {
    if (string_rope_get_len(value) > capacity - used)
        fail(TOO_LARGE);
    size_t len;
    const char *s = JS_ToCStringLen(context, &len, value);
    if (!s)
        fail(MEMORY);
    if (len > capacity - used)
        fail(TOO_LARGE);
    append("\"", 1);
    size_t from = 0;
    for (size_t i = 0; i < len; ++i) {
        unsigned char c = s[i];
        if (c >= 32 && c != '"' && c != '\\')
            continue;
        append(s + from, i - from);
        from = i + 1;
        if (c == '"' || c == '\\') {
            append("\\", 1);
            append(s + i, 1);
        } else {
            static const char controls[] = "\b\t\n\f\r";
            const char *escape = strchr(controls, c);
            if (c && escape) {
                append("\\", 1);
                append(&"btnfr"[escape - controls], 1);
            } else {
                const char *hex = "0123456789abcdef";
                char seq[6] = {'\\', 'u', '0', '0', hex[c >> 4], hex[c & 15]};
                append(seq, sizeof(seq));
            }
        }
    }
    append(s + from, len - from);
    append("\"", 1);
    JS_FreeCString(context, s);
}

static void encode(JSValue value, unsigned depth) {
    if (JS_IsString(value)) {
        quote(value);
    } else if (JS_IsNumber(value) || JS_IsNull(value) || JS_IsBool(value)) {
        if (JS_IsNumber(value)) {
            double n;
            if (JS_ToFloat64(context, &n, value) || !isfinite(n) || fabs(n) > 9007199254740991.0)
                fail(INVALID_JSON);
        }
        size_t len;
        const char *s = JS_ToCStringLen(context, &len, value);
        if (!s)
            fail(MEMORY);
        append(s, len);
        JS_FreeCString(context, s);
    } else {
        if (!JS_IsObject(value))
            fail(INVALID_JSON);
        JSClassID id = JS_GetClassID(value);
        if (id != JS_CLASS_OBJECT && id != JS_CLASS_ARRAY)
            fail(INVALID_JSON);
        for (unsigned i = 0; i < depth; ++i)
            if (JS_StrictEq(context, value, ancestors[i]))
                fail(INVALID_JSON);
        if (depth == 64)
            fail(DEPTH);
        ancestors[depth] = value;
        int array = id == JS_CLASS_ARRAY;
        append(array ? "[" : "{", 1);
        JSPropertyEnum *keys = NULL;
        uint32_t count;
        if (array) {
            if (js_get_length32(context, &count, value))
                fail(INVALID_JSON);
        } else if (JS_GetOwnPropertyNames(context, &keys, &count, value,
                                          JS_GPN_ENUM_ONLY | JS_GPN_STRING_MASK | JS_GPN_SYMBOL_MASK)) {
            fail(INVALID_JSON);
        }
        for (uint32_t i = 0; i < count; ++i) {
            if (i) append(",", 1);
            JSAtom key = array ? JS_NewAtomUInt32(context, i) : keys[i].atom;
            if (!array) {
                JSValue name = JS_AtomToValue(context, key);
                if (!JS_IsString(name)) fail(INVALID_JSON);
                quote(name);
                JS_FreeValue(context, name);
                append(":", 1);
            }
            JSPropertyDescriptor desc;
            if (JS_GetOwnProperty(context, &desc, value, key) != 1 || (desc.flags & JS_PROP_GETSET))
                fail(INVALID_JSON);
            encode(desc.value, depth + 1);
            js_free_desc(context, &desc);
            if (array) JS_FreeAtom(context, key);
        }
        if (keys) JS_FreePropertyEnum(context, keys, count);
        append(array ? "]" : "}", 1);
    }
}

static JSValue request(JSContext *ctx, JSValueConst self, int argc, JSValueConst *argv) {
    if (in_prelude)
        return JS_ThrowTypeError(ctx, "request during prelude");
    if (issued == countof(pending))
        fail(REQUEST_LIMIT);
    if (argc != 2 || !JS_IsString(argv[0]))
        fail(INVALID_JSON);
    unsigned i = issued++;
    if (string_rope_get_len(argv[0]) > request_limit)
        fail(INVALID_JSON);
    pending[i].origin = caller(ctx);
    pending[i].name = JS_ToCStringLen(ctx, &pending[i].name_len, argv[0]);
    if (!pending[i].name || !pending[i].name_len || pending[i].name_len > request_limit)
        fail(INVALID_JSON);
    used = 0;
    capacity = request_limit;
    encode(argv[1], 0);
    pending[i].arguments = js_malloc(ctx, used);
    if (!pending[i].arguments) fail(MEMORY);
    memcpy(pending[i].arguments, encoded, used);
    pending[i].len = used;
    return JS_NewPromiseCapability(ctx, pending[i].callbacks);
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
        item->origin = location;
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

static _Noreturn void exception(JSValue reason) {
    if (JS_IsException(reason))
        reason = JS_GetException(context);
    Location origin = location;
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
    fail(in_prelude || origin.file == prelude_file ? PRELUDE : PROGRAM);
}

static void drain(void) {
    JSContext *ctx;
    while (JS_IsJobPending(runtime))
        if (JS_ExecutePendingJob(runtime, &ctx) < 0)
            exception(JS_EXCEPTION);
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

void init(uint32_t len, uint32_t heap, uint32_t output, uint32_t args) {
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
    prelude_file = JS_NewAtom(context, "prelude.js");
    JSValue global = JS_GetGlobalObject(context);
    JS_DefinePropertyValueStr(context, global, "request", JS_NewCFunction(context, request, "request", 2), 0);
    JS_DefinePropertyValueStr(context, global, "input", parse(len), 0);
}

void evaluate(int part, uint32_t len) {
    in_prelude = part != 2;
    const char *file = part == 0 ? "realm.js" : in_prelude ? "prelude.js" : "user.js";
    location = (Location){1, 1, 0};
    frame.data[len] = 0;
    int flags = JS_EVAL_TYPE_GLOBAL | JS_EVAL_FLAG_STRICT;
    if (!in_prelude) flags |= JS_EVAL_FLAG_ASYNC;
    JSValue value = JS_Eval(context, frame.data, len, file, flags);
    if (JS_IsException(value))
        exception(value);
    drain();
    if (in_prelude) {
        if (unhandled) exception(JS_PromiseResult(context, unhandled->promise));
        if (JS_PromiseState(context, value) == JS_PROMISE_PENDING)
            exception(JS_ThrowTypeError(context, "prelude did not settle"));
        JS_FreeValue(context, value);
    } else {
        main_result = value;
    }
}

void answer(uint32_t number, int reject, uint32_t len) {
    unsigned i = number - 1;
    JSValue result = parse(len);
    if (reject) location = pending[i].origin;
    JSValue done = JS_Call(context, pending[i].callbacks[reject], JS_UNDEFINED, 1, &result);
    JS_FreeValue(context, result);
    JS_FreeValue(context, pending[i].callbacks[0]);
    JS_FreeValue(context, pending[i].callbacks[1]);
    if (JS_IsException(done)) exception(done);
    JS_FreeValue(context, done);
    drain();
}

// A positive size with a nonzero name length is a request. -1 means idle.
int poll(void) {
    if (emitted < issued) {
        unsigned i = emitted++;
        frame.name_len = pending[i].name_len;
        memcpy(frame.data, pending[i].name, frame.name_len);
        memcpy(frame.data + frame.name_len, pending[i].arguments, pending[i].len);
        JS_FreeCString(context, pending[i].name);
        js_free(context, pending[i].arguments);
        return frame.name_len + pending[i].len;
    }
    if (unhandled) {
        location = unhandled->origin;
        exception(JS_PromiseResult(context, unhandled->promise));
    }
    int state = JS_PromiseState(context, main_result);
    if (state == JS_PROMISE_PENDING)
        return -1;
    JSValue result = state < 0 ? main_result : JS_PromiseResult(context, main_result);
    if (state == JS_PROMISE_REJECTED)
        exception(result);
    capacity = output_limit;
    used = 0;
    encode(JS_IsUndefined(result) ? JS_NULL : result, 0);
    frame.name_len = 0;
    memcpy(frame.data, encoded, used);
    return used;
}
