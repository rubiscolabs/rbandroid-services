#!/bin/sh
# Compile GrallocProbe.java into a dex jar: javac --release 17 + d8 + android.jar of the SDK (platforms/android-36*).
set -e
here=$(dirname "$(readlink -f "$0")")
out=${1:?usage: build-probe.sh OUTDIR}
d8=$(ls -d "$HOME"/Android/Sdk/build-tools/*/d8 | sort -V | tail -1)
plat=$(ls -d "$HOME"/Android/Sdk/platforms/android-36*/android.jar | sort -V | tail -1)
mkdir -p "$out/cls" "$out/dex"
rm -rf "$out/cls"; mkdir -p "$out/cls"
javac -nowarn --release 17 -cp "$plat" -d "$out/cls" "$here"/java/*.java
(cd "$out/cls" && jar cf ../classes.jar *.class)
"$d8" --lib "$plat" --min-api 36 --output "$out/dex" "$out/classes.jar"
python3 -I -c "import zipfile,sys; z=zipfile.ZipFile(sys.argv[1],'w',zipfile.ZIP_STORED); z.write(sys.argv[2],'classes.dex')" "$out/grallocprobe.jar" "$out/dex/classes.dex"
echo "$out/grallocprobe.jar"
