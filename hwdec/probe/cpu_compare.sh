#!/system/bin/sh
# Inside the Android sandbox: decodes CLIP with mc_test (hardware = the platform's choice, then --software) and prints the CPU ticks (1/100 s) the codec
# processes (rbhwcodec, mediaswcodec) and the test itself used.  cpu_compare.sh /data/local/tmp/clip-1280x720.frames
clip=$1
hw=$(ps -A | grep rbhwcodec | head -1 | awk '{print $2}'); sw=$(ps -A | grep swcodec | grep -v rbhw | head -1 | awk '{print $2}'); echo "rbhwcodec pid=$hw swcodec pid=$sw"
ticks() { awk '{print $14+$15}' /proc/$1/stat; }
for mode in "" "--software"; do
  h0=$(ticks $hw); s0=$(ticks $sw)
  out=$(LD_PRELOAD=/rbs/libashmem_memfd.so /data/local/tmp/mc_test $clip $mode 2>&1 | grep -E "CODEC|RESULT")
  h1=$(ticks $hw); s1=$(ticks $sw)
  echo "mode=${mode:-platform-choice} :: $(echo $out | tr '\n' ' ')"
  echo "   rbhwcodec cpu=$((h1-h0)) ticks  mediaswcodec cpu=$((s1-s0)) ticks"
done
