//! Legacy BIOS (CSM) boot for an installed disk: what `grub-bios-setup` does for a GPT disk with
//! a BIOS boot partition, without shipping GRUB's tools.
//!
//! GRUB's `core.img` (built by `os-builder/build-iso.sh`, it loads `/EFI/FavorOS/grub.cfg` from
//! the ESP like the UEFI loader) goes into the BIOS boot partition; GRUB's `boot.img` goes into
//! the MBR boot code, pointing at it. The partition table and disk signature stay as they are.

use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

const SECTOR: usize = 512;
/// `boot.img`: LBA of the first `core.img` sector (u64).
const KERNEL_SECTOR: usize = 0x5c;
/// `boot.img`: boot drive (0xff: the one the BIOS booted from).
const BOOT_DRIVE: usize = 0x64;
/// `boot.img`: jump over the workaround for BIOSes that pass a wrong drive number.
const DRIVE_CHECK: usize = 0x66;
/// MBR: DOS BPB area GRUB keeps from the old sector.
const BPB: std::ops::Range<usize> = 0x03..0x5a;
/// MBR: disk signature, partition table and 0x55AA.
const TABLE: std::ops::Range<usize> = 0x1b8..0x200;
/// `core.img` first sector (diskboot): its blocklist, 12 bytes at the end (start u64, len u16,
/// segment u16); the entry below it ends the list.
const BLOCKLIST: usize = SECTOR - 12;
const CORE_SEGMENT: u16 = 0x820;

/// The sectors to write: the MBR with `boot.img` and `core.img` with its blocklist, for a
/// BIOS boot partition starting at `part_start` (LBA) and `part_sectors` long.
pub fn prepare(
    old_mbr: &[u8],
    boot_img: &[u8],
    core_img: &[u8],
    part_start: u64,
    part_sectors: u64,
) -> Result<(Vec<u8>, Vec<u8>), String> {
    if old_mbr.len() < SECTOR || boot_img.len() != SECTOR || core_img.len() < SECTOR {
        return Err("BIOS boot: bad boot.img/core.img".into());
    }
    let core_sectors = core_img.len().div_ceil(SECTOR);
    if core_sectors as u64 > part_sectors || core_sectors > u16::MAX as usize {
        return Err(format!("BIOS boot: core.img ({core_sectors} sectors) does not fit the partition ({part_sectors})"));
    }
    let mut core = core_img.to_vec();
    core.resize(core_sectors * SECTOR, 0);
    core[BLOCKLIST - 12..BLOCKLIST].fill(0);
    core[BLOCKLIST..BLOCKLIST + 8].copy_from_slice(&(part_start + 1).to_le_bytes());
    core[BLOCKLIST + 8..BLOCKLIST + 10].copy_from_slice(&((core_sectors - 1) as u16).to_le_bytes());
    core[BLOCKLIST + 10..BLOCKLIST + 12].copy_from_slice(&CORE_SEGMENT.to_le_bytes());

    let mut mbr = boot_img.to_vec();
    mbr[BPB].copy_from_slice(&old_mbr[BPB]);
    mbr[KERNEL_SECTOR..KERNEL_SECTOR + 8].copy_from_slice(&part_start.to_le_bytes());
    mbr[BOOT_DRIVE] = 0xff;
    mbr[DRIVE_CHECK] = 0x90;
    mbr[DRIVE_CHECK + 1] = 0x90;
    mbr[TABLE].copy_from_slice(&old_mbr[TABLE]);
    // Many BIOSes boot a disk only when an MBR partition is marked active. UEFI wants the opposite
    // of the protective one: with that mark a strict firmware does not take the disk for GPT,
    // finds no EFI partition and shows no boot device at all. So the mark goes to an empty entry
    // of its own, as on our install media, and the disk starts either way, however the
    // computer was started when it was installed.
    let entry = |i: usize| 0x1be + 16 * i;
    for i in 0..4 {
        mbr[entry(i)] = 0x00;
    }
    if let Some(i) = (0..4).find(|i| mbr[entry(*i) + 4] == 0) {
        // Type 0, one sector at 0: no partition for anybody.
        mbr[entry(i)..entry(i) + 16].copy_from_slice(&[0x80, 0, 1, 0, 0, 0, 1, 0, 0, 0, 0, 0, 1, 0, 0, 0]);
    }
    Ok((mbr, core))
}

/// Writes BIOS boot onto `disk` (e.g. `/dev/sda`) whose BIOS boot partition is `part`
/// (e.g. `/dev/sda3`), from GRUB's images in `images` (`boot.img`, `core.img`).
pub fn install(disk: &str, part: &str, images: &Path) -> Result<(), String> {
    let name = Path::new(part).file_name().and_then(|n| n.to_str()).ok_or("BIOS boot: partition name")?;
    let sys = |f: &str| -> Result<u64, String> {
        fs::read_to_string(format!("/sys/class/block/{name}/{f}"))
            .map_err(|e| format!("BIOS boot: {part} {f}: {e}"))?
            .trim()
            .parse()
            .map_err(|e| format!("BIOS boot: {part} {f}: {e}"))
    };
    write(disk, sys("start")?, sys("size")?, images)
}

/// [`install`] with the partition's position given (sectors of 512 bytes).
pub fn write(disk: &str, part_start: u64, part_sectors: u64, images: &Path) -> Result<(), String> {
    let boot_img = fs::read(images.join("boot.img")).map_err(|e| format!("boot.img: {e}"))?;
    let core_img = fs::read(images.join("core.img")).map_err(|e| format!("core.img: {e}"))?;
    let mut dev = OpenOptions::new().read(true).write(true).open(disk).map_err(|e| format!("{disk}: {e}"))?;
    let mut old = vec![0u8; SECTOR];
    dev.read_exact(&mut old).map_err(|e| format!("{disk}: {e}"))?;
    let (mbr, core) = prepare(&old, &boot_img, &core_img, part_start, part_sectors)?;
    dev.seek(SeekFrom::Start(part_start * SECTOR as u64)).map_err(|e| format!("{disk}: {e}"))?;
    dev.write_all(&core).map_err(|e| format!("{disk}: {e}"))?;
    dev.seek(SeekFrom::Start(0)).map_err(|e| format!("{disk}: {e}"))?;
    dev.write_all(&mbr).map_err(|e| format!("{disk}: {e}"))?;
    dev.sync_all().map_err(|e| format!("{disk}: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mbr_points_at_core_and_keeps_the_partition_table() {
        let mut old = vec![0u8; SECTOR];
        old[0x1b8..0x1bc].copy_from_slice(&[1, 2, 3, 4]);
        old[0x1be + 4] = 0xee;
        old[0x1fe] = 0x55;
        old[0x1ff] = 0xaa;
        let boot = vec![0xaau8; SECTOR];
        let core = vec![0x11u8; SECTOR * 3 + 7];
        let (mbr, c) = prepare(&old, &boot, &core, 2048, 2048).unwrap();
        assert_eq!(u64::from_le_bytes(mbr[0x5c..0x64].try_into().unwrap()), 2048);
        assert_eq!(mbr[0x64], 0xff);
        assert_eq!(&mbr[0x1b8..0x1bc], &[1, 2, 3, 4]);
        assert_eq!(mbr[0x1be], 0x00, "a strict UEFI wants the protective entry inactive");
        assert_eq!((mbr[0x1ce], mbr[0x1d2]), (0x80, 0), "a BIOS wants an active one: an empty entry");
        assert_eq!(&mbr[0x1fe..], &[0x55, 0xaa]);
        assert_eq!(c.len(), SECTOR * 4);
        assert_eq!(u64::from_le_bytes(c[0x1f4..0x1fc].try_into().unwrap()), 2049);
        assert_eq!(u16::from_le_bytes([c[0x1fc], c[0x1fd]]), 3);
        assert_eq!(u16::from_le_bytes([c[0x1fe], c[0x1ff]]), 0x820);
        assert!(prepare(&old, &boot, &vec![0u8; SECTOR * 5], 2048, 4).is_err());
        // Written again, over the mark of an older version: the same table, no second empty entry.
        old = mbr;
        old[0x1be] = 0x80;
        let (again, _) = prepare(&old, &boot, &core, 2048, 2048).unwrap();
        assert_eq!(again[0x1be], 0x00);
        assert_eq!((0..4).filter(|i| again[0x1be + 16 * i] == 0x80).count(), 1);
        assert_eq!(prepare(&again, &boot, &core, 2048, 2048).unwrap().0, again);
    }

    /// Writes BIOS boot onto a disk image named by `FAVOR_BIOS_TEST_DISK` (GPT, BIOS boot
    /// partition 3) from `FAVOR_BIOS_TEST_IMAGES`; for checking a boot in a VM.
    #[test]
    #[ignore]
    fn write_test_disk() {
        let disk = std::env::var("FAVOR_BIOS_TEST_DISK").unwrap();
        let images = std::env::var("FAVOR_BIOS_TEST_IMAGES").unwrap();
        write(&disk, 2048, 2048, Path::new(&images)).unwrap();
    }
}
