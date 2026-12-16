#!/bin/sh
# Compile SfProbe.java into a dex jar (javac --release 8 + d8 from the SDK), like tools/android/smoke/build-hello.sh.
set -e
here=$(dirname "$(readlink -f "$0")")
out=${1:?usage: build-probe.sh OUTDIR}
d8=$(ls -d "$HOME"/Android/Sdk/build-tools/*/d8 | sort -V | tail -1)
plat=$(ls -d "$HOME"/Android/Sdk/platforms/android-*/android.jar | sort -V | tail -1)
mkdir -p "$out/cls" "$out/dex"
javac -nowarn --release 8 -cp "$plat" -d "$out/cls" "$here"/java/*.java 2>&1 | grep -v '^warning\|^Note\|^[0-9]* warning' || true
(cd "$out/cls" && jar cf ../classes.jar *.class)
"$d8" --lib "$plat" --output "$out/dex" "$out/classes.jar"
python3 -I -c "import zipfile,sys; z=zipfile.ZipFile(sys.argv[1],'w',zipfile.ZIP_STORED); z.write(sys.argv[2],'classes.dex')" "$out/sfprobe.jar" "$out/dex/classes.dex"
echo "$out/sfprobe.jar"
