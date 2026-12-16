// Host shim for bionic's async_safe/CHECK.h.
#pragma once
#include <stdlib.h>
#include <stdio.h>
#define CHECK(c) do { if (!(c)) { fprintf(stderr, "CHECK failed: %s\n", #c); abort(); } } while (0)
