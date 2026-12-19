// SPDX-License-Identifier: GPL-2.0-or-later
//! MBR and GPT partition table parsing.

use crate::io::*;
use std::sync::Arc;

#[derive(Clone)]
pub struct Partition {
    pub index: usize,
    pub scheme: &'static str,
    pub kind: String,
    pub label: String,
    pub start: u64,   // bytes
    pub length: u64,  // bytes
    pub bootable: bool,
    pub uuid: String,
}

pub fn parse(dev: &Arc<dyn BlockDevice>) -> Vec<Partition> {
    let mut out = Vec::new();
    let mbr = match read_vec(&**dev, 0, 512) {
        Ok(v) => v,
        Err(_) => return out,
    };
    // GPT?  Check the protective/primary GPT header at LBA 1 before
    // insisting on an MBR boot signature: UDIF DMG images made by hdiutil
    // leave sector 0 zeroed (no 0x55AA) and store the GPT header at LBA 1.
    if let Ok(hdr) = read_vec(&**dev, 512, 512) {
        if &hdr[0..8] == b"EFI PART" {
            return parse_gpt(dev, &hdr);
        }
    }
    if mbr[510] != 0x55 || mbr[511] != 0xaa {
        return out;
    }
    let mut idx = 0usize;
    for i in 0..4 {
        let b = 446 + i * 16;
        let ptype = mbr[b + 4];
        let start = rd_le32(&mbr, b + 8) as u64;
        let sectors = rd_le32(&mbr, b + 12) as u64;
        if ptype == 0 || sectors == 0 {
            continue;
        }
        idx += 1;
        out.push(Partition {
            index: idx,
            scheme: "mbr",
            kind: mbr_type_name(ptype),
            label: String::new(),
            start: start * 512,
            length: sectors * 512,
            bootable: mbr[b] == 0x80,
            uuid: String::new(),
        });
        if ptype == 0x05 || ptype == 0x0f || ptype == 0x85 {
            // extended partition chain
            let base = start;
            let mut ebr_lba = start;
            for _ in 0..128 {
                let ebr = match read_vec(&**dev, ebr_lba * 512, 512) {
                    Ok(v) => v,
                    Err(_) => break,
                };
                if ebr[510] != 0x55 || ebr[511] != 0xaa {
                    break;
                }
                let mut next = 0u64;
                for j in 0..2 {
                    let eb = 446 + j * 16;
                    let et = ebr[eb + 4];
                    let es = rd_le32(&ebr, eb + 8) as u64;
                    let en = rd_le32(&ebr, eb + 12) as u64;
                    if et == 0 || en == 0 {
                        continue;
                    }
                    if j == 1 {
                        next = es;
                        continue;
                    }
                    idx += 1;
                    out.push(Partition {
                        index: idx,
                        scheme: "mbr",
                        kind: mbr_type_name(et),
                        label: String::new(),
                        start: (base + es) * 512,
                        length: en * 512,
                        bootable: ebr[eb] == 0x80,
                        uuid: String::new(),
                    });
                }
                if next == 0 {
                    break;
                }
                ebr_lba = base + next;
            }
        }
    }
    out
}

fn parse_gpt(dev: &Arc<dyn BlockDevice>, hdr: &[u8]) -> Vec<Partition> {
    let mut out = Vec::new();
    let entry_lba = rd_le64(hdr, 72);
    let num = rd_le32(hdr, 80) as usize;
    let esz = rd_le32(hdr, 84) as usize;
    if num == 0 || num > 1024 || esz < 128 || esz > 4096 {
        return out;
    }
    let raw = match read_vec(&**dev, entry_lba * 512, num * esz) {
        Ok(v) => v,
        Err(_) => return out,
    };
    for i in 0..num {
        let e = &raw[i * esz..(i + 1) * esz];
        if e[0..16].iter().all(|&x| x == 0) {
            continue;
        }
        let first = rd_le64(e, 32);
        let last = rd_le64(e, 40);
        let mut name = String::new();
        for c in e[56..128].chunks(2) {
            let u = u16::from_le_bytes([c[0], c[1]]);
            if u == 0 {
                break;
            }
            name.push(char::from_u32(u as u32).unwrap_or('?'));
        }
        out.push(Partition {
            index: out.len() + 1,
            scheme: "gpt",
            kind: gpt_type_name(&e[0..16]),
            label: name,
            start: first * 512,
            length: (last + 1).saturating_sub(first) * 512,
            bootable: false,
            uuid: guid_str(&e[16..32]),
        });
    }
    out
}

fn guid_str(b: &[u8]) -> String {
    format!(
        "{:08x}-{:04x}-{:04x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
        u16::from_le_bytes([b[4], b[5]]),
        u16::from_le_bytes([b[6], b[7]]),
        b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
    )
}

fn gpt_type_name(g: &[u8]) -> String {
    // Linux filesystem / home / swap / EFI system / MS basic data
    let table: &[(&str, &str)] = &[
        ("0fc63daf-8483-4772-8e79-3d69d8477de4", "Linux filesystem"),
        ("933ac7e1-2eb4-4f13-b844-0e14e2aef915", "Linux /home"),
        ("0657fd6d-a4ab-43c4-84e5-0933c84b4f4f", "Linux swap"),
        ("c12a7328-f81f-11d2-ba4b-00a0c93ec93b", "EFI System"),
        ("ebd0a0a2-b9e5-4433-87c0-68b6b72699c7", "Microsoft basic data"),
        ("e3c9e316-0b5c-4db8-817d-f92df00215ae", "Microsoft reserved"),
        ("de94bba4-06d1-4d40-a16a-bfd50179d6ac", "Windows recovery"),
        ("48465300-0000-11aa-aa11-00306543ecac", "Apple HFS+"),
        ("7c3457ef-0000-11aa-aa11-00306543ecac", "Apple APFS"),
        ("21686148-6449-6e6f-744e-656564454649", "BIOS boot"),
        ("4f68bce3-e8cd-4db1-96e7-fbcaf984b709", "Linux x86-64 root"),
        ("e6d6d379-f507-44c2-a23c-238f2a3df928", "Linux LVM"),
    ];
    let s = guid_str(g);
    for (gu, name) in table {
        if *gu == s {
            return (*name).into();
        }
    }
    format!("GUID {s}")
}

fn mbr_type_name(t: u8) -> String {
    let n = match t {
        0x01 => "FAT12",
        0x04 => "FAT16 <32M",
        0x05 => "Extended (CHS)",
        0x06 => "FAT16",
        0x07 => "NTFS/exFAT/HPFS",
        0x0b => "FAT32 (CHS)",
        0x0c => "FAT32 (LBA)",
        0x0e => "FAT16 (LBA)",
        0x0f => "Extended (LBA)",
        0x82 => "Linux swap",
        0x83 => "Linux",
        0x85 => "Linux extended",
        0x8e => "Linux LVM",
        0xa5 => "FreeBSD",
        0xa8 => "macOS UFS",
        0xaf => "macOS HFS+",
        0xee => "GPT protective",
        0xef => "EFI System",
        0xfd => "Linux raid",
        _ => return format!("type {t:#04x}"),
    };
    n.to_string()
}
