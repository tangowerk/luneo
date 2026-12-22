#!/bin/sh
# Builds target/luneo-beam.img, an SD card image: firmware, config.txt and the kernel on one FAT32 partition.
# Needs curl, mtools, dosfstools and sfdisk; no root.
set -eu
cd "$(dirname "$0")/.."
version=1.20260915 # tag of github.com/raspberrypi/firmware, files checked against boot/firmware.sha256
firmware=target/firmware/$version
image=target/luneo-beam.img
sectors=131072 # 64 MiB
start=2048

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
mcopy -i "$image@@$((start * 512))" "$firmware"/* boot/config.txt target/kernel8.img ::
mdir -b -i "$image@@$((start * 512))" ::
ls -l "$image"
