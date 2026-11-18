/* The few libc functions RADE / opus call besides malloc (src/lib.rs),
   memcpy & co. and the maths (Rust's compiler-builtins). There are no
   files: stdio output is dropped, fopen fails. wasm32 build only. */
#include <stddef.h>
#include <stdarg.h>
#include "libc/stdio.h"
#include "libc/stdlib.h"
#include "libc/string.h"

FILE *stdin = 0, *stdout = 0, *stderr = 0;

int printf(const char *fmt, ...) { (void)fmt; return 0; }
int fprintf(FILE *f, const char *fmt, ...) { (void)f; (void)fmt; return 0; }
int vfprintf(FILE *f, const char *fmt, va_list ap) { (void)f; (void)fmt; (void)ap; return 0; }
int snprintf(char *s, size_t n, const char *fmt, ...) { (void)fmt; if (n) s[0] = 0; return 0; }
int sprintf(char *s, const char *fmt, ...) { (void)fmt; s[0] = 0; return 0; }
int fputs(const char *s, FILE *f) { (void)s; (void)f; return 0; }
int puts(const char *s) { (void)s; return 0; }
int fputc(int c, FILE *f) { (void)f; return c; }
int putchar(int c) { return c; }
int fflush(FILE *f) { (void)f; return 0; }
FILE *fopen(const char *path, const char *mode) { (void)path; (void)mode; return 0; }
int fclose(FILE *f) { (void)f; return 0; }
size_t fread(void *p, size_t size, size_t n, FILE *f) { (void)p; (void)size; (void)n; (void)f; return 0; }
size_t fwrite(const void *p, size_t size, size_t n, FILE *f) { (void)p; (void)size; (void)f; return n; }
int fseek(FILE *f, long off, int whence) { (void)f; (void)off; (void)whence; return -1; }
long ftell(FILE *f) { (void)f; return -1; }
int feof(FILE *f) { (void)f; return 1; }

_Noreturn void abort(void) { __builtin_trap(); }
_Noreturn void exit(int code) { (void)code; __builtin_trap(); }
int abs(int x) { return x < 0 ? -x : x; }
long labs(long x) { return x < 0 ? -x : x; }

int strcmp(const char *a, const char *b)
{
    while (*a && *a == *b) { a++; b++; }
    return (unsigned char)*a - (unsigned char)*b;
}

int strncmp(const char *a, const char *b, size_t n)
{
    for (; n; n--, a++, b++) {
        if (*a != *b || !*a) return (unsigned char)*a - (unsigned char)*b;
    }
    return 0;
}

char *strcpy(char *restrict d, const char *restrict s)
{
    char *r = d;
    while ((*d++ = *s++)) {}
    return r;
}

char *strncpy(char *restrict d, const char *restrict s, size_t n)
{
    size_t i = 0;
    for (; i < n && s[i]; i++) d[i] = s[i];
    for (; i < n; i++) d[i] = 0;
    return d;
}

void qsort(void *base, size_t n, size_t size, int (*cmp)(const void *, const void *))
{
    /* insertion sort: only small arrays are sorted */
    unsigned char *b = base;
    unsigned char tmp[256];
    if (size > sizeof tmp) __builtin_trap();
    for (size_t i = 1; i < n; i++) {
        size_t j = i;
        memcpy(tmp, b + i * size, size);
        while (j > 0 && cmp(b + (j - 1) * size, tmp) > 0) {
            memcpy(b + j * size, b + (j - 1) * size, size);
            j--;
        }
        memcpy(b + j * size, tmp, size);
    }
}
