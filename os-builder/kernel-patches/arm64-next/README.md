Patches for the next kernel of the arm64 devices. They are not applied: the common kernel is fixed by
checksum (`os-builder/arm64/devices/tb323fu/kernel*.sha256`) and tested on devices as it is. When that
kernel is built anew, move them to `sm/`, update the checksums and test on every device.
