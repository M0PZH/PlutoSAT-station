#ifndef PLUTOSAT_STDIO_H
#define PLUTOSAT_STDIO_H
#include <stddef.h>
#include <stdarg.h>
/* No files: stdout/stderr output is dropped (see libc_shim.c). */
typedef struct plutosat_FILE FILE;
#ifdef PLUTOSAT_RADE_NATIVE
/* Native builds (plutosatd): the C code's diagnostics are dropped here
   too, without touching the process's real stdio. */
#define stdin ((FILE *)0)
#define stdout ((FILE *)0)
#define stderr ((FILE *)0)
#define EOF (-1)
#define SEEK_SET 0
#define SEEK_CUR 1
#define SEEK_END 2
static inline int printf(const char *fmt, ...) { (void)fmt; return 0; }
static inline int fprintf(FILE *f, const char *fmt, ...) { (void)f; (void)fmt; return 0; }
static inline int vfprintf(FILE *f, const char *fmt, va_list ap) { (void)f; (void)fmt; (void)ap; return 0; }
static inline int snprintf(char *s, size_t n, const char *fmt, ...) { (void)fmt; if (n) s[0] = 0; return 0; }
static inline int sprintf(char *s, const char *fmt, ...) { (void)fmt; s[0] = 0; return 0; }
static inline int fputs(const char *s, FILE *f) { (void)s; (void)f; return 0; }
static inline int puts(const char *s) { (void)s; return 0; }
static inline int fputc(int c, FILE *f) { (void)f; return c; }
static inline int putchar(int c) { return c; }
static inline int fflush(FILE *f) { (void)f; return 0; }
static inline FILE *fopen(const char *path, const char *mode) { (void)path; (void)mode; return 0; }
static inline int fclose(FILE *f) { (void)f; return 0; }
static inline size_t fread(void *p, size_t size, size_t n, FILE *f) { (void)p; (void)size; (void)n; (void)f; return 0; }
static inline size_t fwrite(const void *p, size_t size, size_t n, FILE *f) { (void)p; (void)size; (void)f; return n; }
static inline int fseek(FILE *f, long off, int whence) { (void)f; (void)off; (void)whence; return -1; }
static inline long ftell(FILE *f) { (void)f; return -1; }
static inline int feof(FILE *f) { (void)f; return 1; }
#else
typedef struct plutosat_FILE FILE;
extern FILE *stdin, *stdout, *stderr;
#define EOF (-1)
#define SEEK_SET 0
#define SEEK_CUR 1
#define SEEK_END 2
int printf(const char *fmt, ...);
int fprintf(FILE *f, const char *fmt, ...);
int vfprintf(FILE *f, const char *fmt, va_list ap);
int snprintf(char *s, size_t n, const char *fmt, ...);
int sprintf(char *s, const char *fmt, ...);
int fputs(const char *s, FILE *f);
int puts(const char *s);
int fputc(int c, FILE *f);
int putchar(int c);
int fflush(FILE *f);
FILE *fopen(const char *path, const char *mode);
int fclose(FILE *f);
size_t fread(void *p, size_t size, size_t n, FILE *f);
size_t fwrite(const void *p, size_t size, size_t n, FILE *f);
int fseek(FILE *f, long off, int whence);
long ftell(FILE *f);
int feof(FILE *f);
#endif
#endif
