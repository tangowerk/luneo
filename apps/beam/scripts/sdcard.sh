#!/bin/sh
# Builds target/luneo-beam.img, an SD card image: firmware, config.txt and the kernel on one FAT32 partition.
# HDMI=1 uses the HDMI port away from USB-C (default 0, next to it). START=576i50 or another mode: what the receiver
# shows after power on (default 480p60 over HDMI; SCART from 240p60, 288p50, 480i60, 576i50).
# Needs curl, mtools, dosfstools and sfdisk; no root.
set -eu
cd "$(dirname "$0")/.."
version=1.20260915 # tag of github.com/raspberrypi/firmware, files checked against boot/firmware.sha256
firmware=target/firmware/$version
image=target/luneo-beam.img
sectors=131072 # 64 MiB
start=2048
config=target/config.txt

case ${HDMI:=0} in
    0) cp boot/config.txt $config ;;
    1) sed '/^hdmi_/{s/:0=/:x=/;s/:1=/:0=/;s/:x=/:1=/}' boot/config.txt > $config ;;
    *) echo "HDMI must be 0 or 1" >&2; exit 1 ;;
esac
case ${START:=480p60} in
    480p60|576p50|720p50|720p60|240p60|288p50|480i60|576i50|240p60-256|288p50-256|240p60-320|288p50-320|240p60-384) echo "# start $START" >> $config ;;
    *) echo "no mode $START" >&2; exit 1 ;;
esac
scripts/build.sh
mkdir -p "$firmware"
while read -r _ file; do
    [ -f "$firmware/$file" ] ||
        curl -fsSL -o "$firmware/$file" "https://raw.githubusercontent.com/raspberrypi/firmware/$version/boot/$file"
done < boot/firmware.sha256
(cd "$firmware" && sha256sum --quiet -c ../../../boot/firmware.sha256)

rm -f "$image"
truncate -s $((sectors * 512)) "$image"
echo "start=$start, type=c, bootable" | sfdisk --quiet --label dos "$image"
mkfs.fat -F 32 -s 1 -n LUNEO-BEAM --offset $start "$image" $(((sectors - start) / 2)) > /dev/null
mcopy -i "$image@@$((start * 512))" "$firmware"/* $config target/kernel8.img ::
mdir -b -i "$image@@$((start * 512))" ::
ls -l "$image"
