#!/bin/bash
# Build the real-AOSP host cross-check tools (needs clang++ and the sources from fetch.sh).
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../../.." && pwd)
SRC=$ROOT/target/cref/src
OUT=$ROOT/target/cref
"$HERE/fetch.sh" "$SRC" >/dev/null
BL=$SRC/bionic/libc
CXX=${CXX:-clang++}
COMMON="-std=c++20 -O1 -g -w -include $HERE/shim/bionic_compat.h -I$HERE/shim -I$BL -I$BL/include -I$BL/system_properties/include/system_properties -I$BL/system_properties/include"
$CXX $COMMON -I$SRC/core/property_service/libpropertyinfoparser/include -I$SRC/core/property_service/libpropertyinfoserializer/include \
  -I$SRC/core/property_service/libpropertyinfoserializer \
  -o "$OUT/cref_pi" "$HERE/cref_pi.cpp" \
  $SRC/core/property_service/libpropertyinfoparser/property_info_parser.cpp \
  $SRC/core/property_service/libpropertyinfoserializer/{property_info_file,property_info_serializer,trie_builder,trie_serializer}.cpp
$CXX $COMMON -I$SRC/core/property_service/libpropertyinfoparser/include \
  -o "$OUT/cref_props" "$HERE/cref_props.cpp" \
  $BL/system_properties/{context_node,contexts_serialized,contexts_split,prop_area,prop_info,system_properties}.cpp \
  $SRC/core/property_service/libpropertyinfoparser/property_info_parser.cpp
echo "built $OUT/cref_pi $OUT/cref_props"
