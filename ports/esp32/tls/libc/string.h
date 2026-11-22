/* The part of <string.h> BearSSL uses, so that the HTTPS front builds with
 * any C compiler for the chip, with or without a C library's headers
 * (Espressif's GCC has newlib's; clang and zig have none for a bare chip).
 * The functions themselves are the chip ROM's and Rust's (compiler_builtins). */
#ifndef UCORE_STRING_H
#define UCORE_STRING_H

#include <stddef.h>

void *memcpy(void *dst, const void *src, size_t n);
void *memmove(void *dst, const void *src, size_t n);
void *memset(void *dst, int c, size_t n);
int memcmp(const void *a, const void *b, size_t n);
size_t strlen(const char *s);

#endif
