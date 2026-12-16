#!/bin/bash
# Fast compile check of the suite app sources against android.jar; prints "file:line: msg [symbol]" one per line.
. "$(dirname "$0")/common.sh"
jar=$(ls -d "$SDK"/platforms/android-36* | sort -V | tail -1)/android.jar
out=$ORACLE_WORK/javac-check; rm -rf "$out"; mkdir -p "$out"
javac -Xmaxerrs 2000 -Xlint:none --release 17 -cp "$jar" -d "$out" $(find "$ORACLE_ROOT/tools/android/boot/suite-apk/src" -name '*.java') 2>&1 \
 | awk '/error:/{f=$0; sub(/.*suite\//,"",f); getline l2; getline l3; getline l4; sym=""; if (l4 ~ /symbol:/) sym=l4; else if (l3 ~ /symbol:/) sym=l3; else if (l2 ~ /symbol:/) sym=l2; print f " " sym}' | sed 's/  */ /g'
