#!/bin/bash
# Fetch the AOSP (android16-qpr2-release) sources that the cross-check compiles on the host.
# Reference material only: they are downloaded into $OUT (default: <repo>/target/cref/src) and
# never copied into the repository.
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
OUT=${1:-$HERE/../../../../target/cref/src}
mkdir -p "$OUT"
B=https://android.googlesource.com/platform
get() { # repo path dest
  local dest="$OUT/$3"
  [ -s "$dest" ] && return 0
  mkdir -p "$(dirname "$dest")"
  curl -fsS "$B/$1/+/refs/heads/android16-qpr2-release/$2?format=TEXT" | base64 -d > "$dest"
}
for f in context_node.cpp contexts_serialized.cpp contexts_split.cpp prop_area.cpp prop_info.cpp system_properties.cpp \
         include/system_properties/{context_node,contexts,contexts_pre_split,contexts_serialized,contexts_split,prop_area,prop_info,properties_filename,system_properties}.h; do
  get bionic libc/system_properties/$f bionic/libc/system_properties/$f
done
get bionic libc/include/sys/system_properties.h bionic/libc/include/sys/system_properties.h
for f in bionic_futex.h bionic_lock.h ErrnoRestorer.h ScopedFd.h bionic_defs.h; do
  get bionic libc/private/$f bionic/libc/private/$f
done
get bionic libc/platform/bionic/macros.h bionic/libc/platform/bionic/macros.h
P=property_service
for f in libpropertyinfoparser/property_info_parser.cpp libpropertyinfoparser/include/property_info_parser/property_info_parser.h \
         libpropertyinfoserializer/property_info_file.cpp libpropertyinfoserializer/property_info_serializer.cpp \
         libpropertyinfoserializer/space_tokenizer.h libpropertyinfoserializer/trie_builder.cpp libpropertyinfoserializer/trie_builder.h \
         libpropertyinfoserializer/trie_node_arena.h libpropertyinfoserializer/trie_serializer.cpp libpropertyinfoserializer/trie_serializer.h \
         libpropertyinfoserializer/include/property_info_serializer/property_info_serializer.h; do
  get system/core $P/$f core/$P/$f
done
echo "fetched into $OUT"
