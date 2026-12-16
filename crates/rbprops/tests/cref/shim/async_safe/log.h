// Host shim for bionic's async_safe/log.h (cross-check build only).
#pragma once
#include <stdio.h>
#include <stdarg.h>
enum { ANDROID_LOG_WARN = 5, ANDROID_LOG_ERROR = 6 };
static inline int async_safe_format_log(int, const char*, const char* fmt, ...) {
  va_list ap; va_start(ap, fmt);
  fputs("[bionic] ", stderr); vfprintf(stderr, fmt, ap); fputc('\n', stderr);
  va_end(ap); return 0;
}
