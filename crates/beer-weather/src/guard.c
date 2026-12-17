/* Guarded calls into the game: a fault (access violation, illegal instruction, ...) in game code
 * or in a read of game memory comes back as its exception code instead of ending the process.
 * Rust cannot catch Windows structured exceptions itself, so these few lines are C (MSVC __try).
 * Each guard wraps only the game call or the copy: no Rust frames sit between __try and the fault. */
#include <windows.h>
#include <string.h>

typedef struct {
    unsigned long long *args;
    unsigned long long *ret;
    int argc;
    int retc;
} beer_weather_native_ctx;

typedef void (*beer_weather_handler)(beer_weather_native_ctx *);

/* Calls a script command's handler. 0, or the exception code it raised. */
int beer_weather_call_native(void *handler, beer_weather_native_ctx *ctx) {
    __try {
        ((beer_weather_handler)handler)(ctx);
        return 0;
    } __except (EXCEPTION_EXECUTE_HANDLER) {
        return (int)GetExceptionCode();
    }
}

/* Copies n bytes from game memory. 0, or the exception code (the destination is then zeroed). */
int beer_weather_read(void *dst, const void *src, size_t n) {
    __try {
        memcpy(dst, src, n);
        return 0;
    } __except (EXCEPTION_EXECUTE_HANDLER) {
        memset(dst, 0, n);
        return (int)GetExceptionCode();
    }
}

/* i32 Weather_GetTypeIndexFromHash(u32 hash). */
int beer_weather_call_i32_u32(void *fn, unsigned int a, int *out) {
    __try {
        *out = ((int (*)(unsigned int))fn)(a);
        return 0;
    } __except (EXCEPTION_EXECUTE_HANDLER) {
        *out = -1;
        return (int)GetExceptionCode();
    }
}

/* void Weather_ResetForcedTransition(u8). */
int beer_weather_call_void_u8(void *fn, unsigned char a) {
    __try {
        ((void (*)(unsigned char))fn)(a);
        return 0;
    } __except (EXCEPTION_EXECUTE_HANDLER) {
        return (int)GetExceptionCode();
    }
}

/* void Weather_SetNowPersist(u32 index, u8 flags). */
int beer_weather_call_void_u32_u8(void *fn, unsigned int a, unsigned char b) {
    __try {
        ((void (*)(unsigned int, unsigned char))fn)(a, b);
        return 0;
    } __except (EXCEPTION_EXECUTE_HANDLER) {
        return (int)GetExceptionCode();
    }
}

/* void Weather_ClearPersist(). */
int beer_weather_call_void(void *fn) {
    __try {
        ((void (*)(void))fn)();
        return 0;
    } __except (EXCEPTION_EXECUTE_HANDLER) {
        return (int)GetExceptionCode();
    }
}
