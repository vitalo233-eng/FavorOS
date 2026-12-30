#!/bin/sh
# Runs favor_boot of ./init (Favor Boot out of boot_a, or from inside a trial kernel) offline: an image made by
# ../favor-boot-image.py from small fakes, a fake disk with a GPT whose boot_a or boot_b is active,
# a fake /sys/class/block. Checks what lands in the root and which slot is told.
#
#   sh os-builder/arm64/devices/tb321fu/initramfs/test-favor-boot.sh [SHELL ...]
set -u
here=$(cd "$(dirname "$0")" && pwd)
[ $# -gt 0 ] || {
	command -v busybox >/dev/null && set -- "busybox sh"
	command -v dash >/dev/null && set -- "$@" dash
}
fails=0; runs=0
ok() { runs=$((runs + 1)); echo "  ok   $*"; }
bad() { runs=$((runs + 1)); fails=$((fails + 1)); echo "  FAIL $*"; }

W=$(mktemp -d /tmp/tb321fu-favor-boot.XXXXXX)
trap 'rm -rf "$W"' EXIT
mkdir -p "$W/in/fi"
head -c 5000 /dev/urandom | gzip -n > "$W/in/Image.gz"
printf 'favor-init\n' > "$W/in/fi/init"
(cd "$W/in/fi" && echo init | cpio -o -H newc 2>/dev/null) | gzip -n > "$W/in/fi.cpio.gz"
head -c 10001 /dev/urandom > "$W/in/rescue.sqsh"
python3 "$here/../favor-boot-image.py" --kernel "$W/in/Image.gz" --initramfs "$W/in/fi.cpio.gz" \
	--rescue "$W/in/rescue.sqsh" --output "$W/in/boot.img" > /dev/null || { echo "favor-boot-image.py failed"; exit 1; }

# The system compares the first 1660 bytes with the partition (phone_boot::same_head): another first
# stage or Favor Boot beside the same kernel is another image, the same files are the same image.
printf 'another\n' > "$W/in/fi/init"
(cd "$W/in/fi" && echo init | cpio -o -H newc 2>/dev/null) | gzip -n > "$W/in/fi2.cpio.gz"
head -c 10001 /dev/urandom > "$W/in/rescue2.sqsh"
head_of() {
	python3 "$here/../favor-boot-image.py" --kernel "$W/in/Image.gz" --initramfs "$W/in/$1" --rescue "$W/in/$2" --output "$W/in/other.img" > /dev/null &&
		head -c 1660 "$W/in/other.img" | sha256sum
}
first=$(head -c 1660 "$W/in/boot.img" | sha256sum)
[ "$(head_of fi.cpio.gz rescue.sqsh)" = "$first" ] && ok "the same files, the same header" || bad "the same files, another header"
for pair in "fi2.cpio.gz rescue.sqsh" "fi.cpio.gz rescue2.sqsh"; do
	other=$(head_of $pair)
	[ -n "$other" ] && [ "$other" != "$first" ] && ok "$pair: another header" || bad "$pair: the same header"
done
python3 - "$W/in/boot.img" <<'P' && ok "the words of the header" || bad "the words of the header"
import hashlib, sys
b = open(sys.argv[1], 'rb').read()
want = b'favoros.installed=name:userdata favoros.sum=' + hashlib.sha256(b[4096:]).hexdigest()[:32].encode()
sys.exit(b[40] != 4 or b[44:44 + 1536] != want.ljust(1536, b'\0'))
P

# disk: 4 KiB blocks, GPT header in block 1, entries from block 2, 128 bytes each;
# entry ACTIVE (1 or 2) gets attribute bit 50 (byte 6 of the attributes = 0x04)
fake() {
	T=$1; active=$2
	mkdir -p "$T/sys/block/sda/queue" "$T/sys/block/sda/sda1" "$T/sys/block/sda/sda2" "$T/sys/class/block" "$T/dev" "$T/root/tmp" "$T/root/run"
	echo 4096 > "$T/sys/block/sda/queue/logical_block_size"
	for n in 1 2; do
		s=a; [ $n = 2 ] && s=b
		printf 'PARTN=%s\nPARTNAME=boot_%s\n' $n $s > "$T/sys/block/sda/sda$n/uevent"
		ln -s ../../block/sda/sda$n "$T/sys/class/block/sda$n"
	done
	python3 - "$T/dev/sda" "$active" <<'E'
import struct, sys
d = bytearray(4 * 4096)
d[4096:4096 + 8] = b'EFI PART'
struct.pack_into('<Q', d, 4096 + 72, 2)
struct.pack_into('<I', d, 4096 + 84, 128)
a = int(sys.argv[2])
if a:
    d[2 * 4096 + (a - 1) * 128 + 48 + 6] = 0x04
open(sys.argv[1], 'wb').write(d)
E
	cp "$W/in/boot.img" "$T/dev/sda1"
	cp "$W/in/boot.img" "$T/dev/sda2"
}

# the function, with its absolute paths moved under $T
run() {
	SH=$1; T=$2
	{
		echo "say() { echo \"\$@\" >> $T/said; }"
		sed -n '/^gpt_active() {/,/^# <<< functions/p' "$here/init" | sed \
			-e "s#/first.cpio.gz#$T/root/first.cpio.gz#g" \
			-e "s#/favor/rescue.sqsh#$T/root/inside.sqsh#g" \
			-e "s#/favor$T/root/first.cpio.gz#$T/root/inside.cpio.gz#g" \
			-e "s#/sys/class/block#$T/sys/class/block#g" \
			-e "s#/sys/block#$T/sys/block#g" \
			-e "s#/dev/\\\$disk#$T/dev/\$disk#g" \
			-e "s#boot=/dev/#boot=$T/dev/#g" \
			-e "s# /rescue.sqsh# $T/root/rescue.sqsh#g" \
			-e "s#/run/favor-boot#$T/root/run/favor-boot#g" \
			-e "s#cd / \&\&#cd $T/root \&\&#g" \
			-e "s#exec /init#echo handed-over >> $T/said; return 0#g"
		echo "favor_boot; echo \"rc=\$?\" >> $T/said"
	} > "$T/run.sh"
	$SH "$T/run.sh" > "$T/out" 2>&1
}

for SH in "$@"; do
	echo "== $SH"
	for active in 1 2; do
		T="$W/t$active"; rm -rf "$T"; fake "$T" $active; run "$SH" "$T"
		s=a; [ $active = 2 ] && s=b
		if grep -q handed-over "$T/said" && cmp -s "$T/root/rescue.sqsh" "$W/in/rescue.sqsh" &&
			[ "$(cat "$T/root/init" 2>/dev/null)" = favor-init ] &&
			[ "$(cat "$T/root/run/favor-boot/told" 2>/dev/null)" = "androidboot.slot_suffix=_$s" ]; then
			ok "boot_$s active: Favor Boot and the first stage out of it, slot told"
		else
			bad "boot_$s active"; cat "$T/said" "$T/out"
		fi
	done
	T="$W/t0"; rm -rf "$T"; fake "$T" 0; run "$SH" "$T"
	grep -q 'rc=1' "$T/said" && ! grep -q handed-over "$T/said" && ok "no active slot: said" || { bad "no active slot"; cat "$T/said" "$T/out"; }
	T="$W/t3"; rm -rf "$T"; fake "$T" 1; head -c 8192 "$W/in/boot.img" > "$T/dev/sda1"; head -c 300000 /dev/zero >> "$T/dev/sda1"; run "$SH" "$T"
	grep -q 'rc=1' "$T/said" && ! grep -q handed-over "$T/said" && ok "an image without Favor Boot: said" || { bad "no table"; cat "$T/said" "$T/out"; }
	T="$W/t4"; rm -rf "$T"; fake "$T" 0; cp "$W/in/rescue.sqsh" "$T/root/inside.sqsh"; cp "$W/in/fi.cpio.gz" "$T/root/inside.cpio.gz"; run "$SH" "$T"
	grep -q handed-over "$T/said" && cmp -s "$T/root/rescue.sqsh" "$W/in/rescue.sqsh" && [ "$(cat "$T/root/init")" = favor-init ] &&
		ok "a trial kernel: both parts from inside" || { bad "trial"; cat "$T/said" "$T/out"; }
done
echo "$((runs - fails))/$runs passed"
[ $fails -eq 0 ]
