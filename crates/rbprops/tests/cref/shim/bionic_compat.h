// Force-included: the few bionic/cdefs bits the property sources expect from <sys/cdefs.h>.
#pragma once
#include <sys/cdefs.h>
#include <stdint.h>
#ifndef __predict_false
#define __predict_false(x) __builtin_expect(!!(x), 0)
#define __predict_true(x) __builtin_expect(!!(x), 1)
#endif
#ifndef __BIONIC_AVAILABILITY_GUARD
#define __BIONIC_AVAILABILITY_GUARD(x) 1
#define __INTRODUCED_IN(x)
#endif
#ifndef __LIBC_HIDDEN__
#define __LIBC_HIDDEN__ __attribute__((visibility("hidden")))
#endif
#ifndef __always_inline
#define __always_inline __attribute__((always_inline))
#endif
#ifndef __BEGIN_DECLS
#define __BEGIN_DECLS extern "C" {
#define __END_DECLS }
#endif
#include <sys/types.h>
#include <sys/stat.h>
#include <sys/mman.h>
#include <unistd.h>
#include <stdlib.h>
#include <string.h>
#include <errno.h>
#include <stdio.h>
#include <time.h>
#ifndef __unused
#define __unused __attribute__((__unused__))
#endif
// PROP_TREE_FILE etc. come from property_info_parser.h
// the AOSP sources rely on transitive includes of Android's libc++
#ifdef __cplusplus
#include <algorithm>
#include <cstring>
#include <cctype>
#include <string>
#endif
#ifndef XATTR_NAME_SELINUX
#define XATTR_NAME_SELINUX "security.selinux"
#endif
