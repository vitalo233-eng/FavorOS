Sound of phone calls on the Xiaomi 12: from Qualcomm's sound database of the phone (ACDB) to the
sequence of commands the kernel sends to the sound processor (`kernel-patches/sm8450/0012`).
`../pack.sh` runs it; what it makes holds Xiaomi's calibration and is not in git.

From https://github.com/PerQ4/cupid-linux (Toemmsen96, GPL-3.0-or-later).
Without the noise suppressor (`no-ecns`): the sound processor loads it through a service we do not run.

The last two modules of the far end (timed renderer, pop suppressor) are put in the container of the
Linux speaker graph (`LINUX_CONTAINERS`), as stock has them in the container of its speaker. The
renderer gives sound out only at the interrupt of the device: in a container of its own it is silent,
and no command reports an error.
