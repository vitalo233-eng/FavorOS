//! Minimal spec-compliant PE32 / PE32+ binary builder for tests and fixtures.

use crate::{
    DIR_CLR_RUNTIME, DIR_IMPORT, DIR_RESOURCE, DOS_MAGIC, IMAGE_FILE_LARGE_ADDRESS_AWARE,
    MACHINE_AMD64, MACHINE_I386, OPT_MAGIC_PE32, OPT_MAGIC_PE32_PLUS, PE_SIGNATURE, RT_GROUP_ICON,
    RT_ICON, RT_MANIFEST,
};

struct IconSpec {
    id: u16,
    width: u8,
    height: u8,
    data: Vec<u8>,
}

pub struct PeBuilder {
    is_pe32_plus: bool,
    subsystem: u16,
    is_dotnet: bool,
    imports: Vec<(String, Vec<String>)>,
    manifest: Option<String>,
    icons: Vec<IconSpec>,
}

impl PeBuilder {
    pub fn new_x64_gui() -> Self {
        Self {
            is_pe32_plus: true,
            subsystem: 2, // WindowsGui
            is_dotnet: false,
            imports: Vec::new(),
            manifest: None,
            icons: Vec::new(),
        }
    }

    pub fn new_x64_console() -> Self {
        Self {
            is_pe32_plus: true,
            subsystem: 3, // WindowsCui
            is_dotnet: false,
            imports: Vec::new(),
            manifest: None,
            icons: Vec::new(),
        }
    }

    pub fn new_x86_console() -> Self {
        Self {
            is_pe32_plus: false,
            subsystem: 3,
            is_dotnet: false,
            imports: Vec::new(),
            manifest: None,
            icons: Vec::new(),
        }
    }

    pub fn add_import(mut self, dll: &str, funcs: &[&str]) -> Self {
        self.imports.push((
            dll.to_string(),
            funcs.iter().map(|s| s.to_string()).collect(),
        ));
        self
    }

    pub fn with_manifest(mut self, xml: &str) -> Self {
        self.manifest = Some(xml.to_string());
        self
    }

    pub fn with_icon(mut self, id: u16, width: u8, height: u8, data: Vec<u8>) -> Self {
        self.icons.push(IconSpec {
            id,
            width,
            height,
            data,
        });
        self
    }

    pub fn with_dotnet_header(mut self) -> Self {
        self.is_dotnet = true;
        self
    }

    pub fn build(&self) -> Vec<u8> {
        let mut out = vec![0u8; 0x200]; // Headers fit in first 512 bytes (file alignment 0x200)

        // DOS header
        write_u16(&mut out, 0, DOS_MAGIC);
        let pe_off: usize = 0x80;
        write_u32(&mut out, 0x3C, pe_off as u32);

        // PE signature
        write_u32(&mut out, pe_off, PE_SIGNATURE);

        // Sections: .text (RVA 0x1000), .idata (RVA 0x2000), .rsrc (RVA 0x4000)
        let text_rva: u32 = 0x1000;
        let idata_rva: u32 = 0x2000;
        let rsrc_rva: u32 = 0x4000;

        let text_bytes = vec![0xC3u8; 0x200]; // ret
        let idata_bytes = build_idata(&self.imports, idata_rva, self.is_pe32_plus);
        let rsrc_bytes = build_rsrc(self.manifest.as_deref(), &self.icons, rsrc_rva);

        let mut sections: Vec<([u8; 8], u32, Vec<u8>, u32)> = vec![
            (*b".text\0\0\0", text_rva, text_bytes, 0x6000_0020),
        ];
        let mut import_dir = (0u32, 0u32);
        if !idata_bytes.is_empty() {
            import_dir = (idata_rva, idata_bytes.len() as u32);
            sections.push((*b".idata\0\0", idata_rva, idata_bytes, 0xC000_0040));
        }
        let mut rsrc_dir = (0u32, 0u32);
        if !rsrc_bytes.is_empty() {
            rsrc_dir = (rsrc_rva, rsrc_bytes.len() as u32);
            sections.push((*b".rsrc\0\0\0", rsrc_rva, rsrc_bytes, 0x4000_0040));
        }

        // COFF header
        let coff = pe_off + 4;
        let opt_size: u16 = if self.is_pe32_plus { 240 } else { 224 };
        write_u16(
            &mut out,
            coff,
            if self.is_pe32_plus {
                MACHINE_AMD64
            } else {
                MACHINE_I386
            },
        );
        write_u16(&mut out, coff + 2, sections.len() as u16);
        write_u16(&mut out, coff + 16, opt_size);
        write_u16(
            &mut out,
            coff + 18,
            0x0002 | IMAGE_FILE_LARGE_ADDRESS_AWARE,
        );

        // Optional header
        let opt = coff + 20;
        let dir_base = if self.is_pe32_plus {
            write_u16(&mut out, opt, OPT_MAGIC_PE32_PLUS);
            write_u32(&mut out, opt + 16, text_rva);
            write_u64(&mut out, opt + 24, 0x0000_0001_4000_0000);
            write_u32(&mut out, opt + 32, 0x1000); // SectionAlignment
            write_u32(&mut out, opt + 36, 0x200); // FileAlignment
            write_u16(&mut out, opt + 40, 10); // OS major
            write_u16(&mut out, opt + 48, 10); // Subsystem major
            write_u32(&mut out, opt + 56, 0x8000); // SizeOfImage
            write_u32(&mut out, opt + 60, 0x200); // SizeOfHeaders
            write_u16(&mut out, opt + 68, self.subsystem);
            write_u32(&mut out, opt + 108, 16); // NumberOfRvaAndSizes
            opt + 112
        } else {
            write_u16(&mut out, opt, OPT_MAGIC_PE32);
            write_u32(&mut out, opt + 16, text_rva);
            write_u32(&mut out, opt + 28, 0x0040_0000);
            write_u32(&mut out, opt + 32, 0x1000);
            write_u32(&mut out, opt + 36, 0x200);
            write_u16(&mut out, opt + 40, 6);
            write_u16(&mut out, opt + 48, 6);
            write_u32(&mut out, opt + 56, 0x8000);
            write_u32(&mut out, opt + 60, 0x200);
            write_u16(&mut out, opt + 68, self.subsystem);
            write_u32(&mut out, opt + 92, 16);
            opt + 96
        };

        // Write DataDirectories
        write_u32(&mut out, dir_base + DIR_IMPORT * 8, import_dir.0);
        write_u32(&mut out, dir_base + DIR_IMPORT * 8 + 4, import_dir.1);
        write_u32(&mut out, dir_base + DIR_RESOURCE * 8, rsrc_dir.0);
        write_u32(&mut out, dir_base + DIR_RESOURCE * 8 + 4, rsrc_dir.1);
        if self.is_dotnet {
            write_u32(&mut out, dir_base + DIR_CLR_RUNTIME * 8, text_rva);
            write_u32(&mut out, dir_base + DIR_CLR_RUNTIME * 8 + 4, 72);
        }

        // Write section headers and raw section data
        let sec_table = opt + opt_size as usize;
        // Make sure header region is large enough for all section headers
        let min_header_end = align_up(sec_table + sections.len() * 40, 0x200);
        if out.len() < min_header_end {
            out.resize(min_header_end, 0);
            write_u32(&mut out, opt + 60, min_header_end as u32);
        }

        for (idx, (name, rva, raw, chars)) in sections.into_iter().enumerate() {
            let raw_offset = out.len() as u32;
            let raw_len = raw.len() as u32;
            let padded_len = align_up(raw.len(), 0x200);
            out.extend_from_slice(&raw);
            out.resize(raw_offset as usize + padded_len, 0);

            let sh = sec_table + idx * 40;
            out[sh..sh + 8].copy_from_slice(&name);
            write_u32(&mut out, sh + 8, raw_len);
            write_u32(&mut out, sh + 12, rva);
            write_u32(&mut out, sh + 16, padded_len as u32);
            write_u32(&mut out, sh + 20, raw_offset);
            write_u32(&mut out, sh + 36, chars);
        }

        out
    }
}

fn build_idata(imports: &[(String, Vec<String>)], base_rva: u32, is_pe32_plus: bool) -> Vec<u8> {
    if imports.is_empty() {
        return Vec::new();
    }
    let thunk_size = if is_pe32_plus { 8 } else { 4 };
    // Descriptor table: (N + 1) * 20 bytes
    let desc_table_size = (imports.len() + 1) * 20;
    let mut buf = vec![0u8; desc_table_size];

    for (i, (dll, funcs)) in imports.iter().enumerate() {
        let name_off = buf.len();
        buf.extend_from_slice(dll.as_bytes());
        buf.push(0);
        align_vec(&mut buf, 8);

        let mut hint_rvas = Vec::with_capacity(funcs.len());
        for f in funcs {
            let hint_off = buf.len();
            buf.extend_from_slice(&0u16.to_le_bytes()); // Hint
            buf.extend_from_slice(f.as_bytes());
            buf.push(0);
            align_vec(&mut buf, 2);
            hint_rvas.push(base_rva + hint_off as u32);
        }
        align_vec(&mut buf, 8);

        let thunk_off = buf.len();
        for rva in hint_rvas {
            if is_pe32_plus {
                buf.extend_from_slice(&(rva as u64).to_le_bytes());
            } else {
                buf.extend_from_slice(&rva.to_le_bytes());
            }
        }
        buf.extend(std::iter::repeat(0u8).take(thunk_size));

        let d = i * 20;
        write_u32(&mut buf, d, base_rva + thunk_off as u32); // OriginalFirstThunk
        write_u32(&mut buf, d + 12, base_rva + name_off as u32); // Name
        write_u32(&mut buf, d + 16, base_rva + thunk_off as u32); // FirstThunk
    }
    buf
}

fn build_rsrc(manifest: Option<&str>, icons: &[IconSpec], base_rva: u32) -> Vec<u8> {
    // Collect (type_id, Vec<(res_id, payload)>)
    let mut groups: Vec<(u32, Vec<(u32, Vec<u8>)>)> = Vec::new();

    if !icons.is_empty() {
        let icon_items: Vec<(u32, Vec<u8>)> = icons
            .iter()
            .map(|ic| (ic.id as u32, ic.data.clone()))
            .collect();
        groups.push((RT_ICON, icon_items));

        // Build RT_GROUP_ICON payload
        let mut grp = Vec::new();
        grp.extend_from_slice(&0u16.to_le_bytes());
        grp.extend_from_slice(&1u16.to_le_bytes());
        grp.extend_from_slice(&(icons.len() as u16).to_le_bytes());
        for ic in icons {
            grp.push(ic.width);
            grp.push(ic.height);
            grp.push(0); // ColorCount
            grp.push(0); // Reserved
            grp.extend_from_slice(&1u16.to_le_bytes()); // Planes
            grp.extend_from_slice(&32u16.to_le_bytes()); // BitCount
            grp.extend_from_slice(&(ic.data.len() as u32).to_le_bytes());
            grp.extend_from_slice(&ic.id.to_le_bytes());
        }
        groups.push((RT_GROUP_ICON, vec![(1, grp)]));
    }

    if let Some(xml) = manifest {
        groups.push((RT_MANIFEST, vec![(1, xml.as_bytes().to_vec())]));
    }

    if groups.is_empty() {
        return Vec::new();
    }

    // Two-pass layout: root dir -> type dirs -> lang dirs -> data entries -> raw payloads
    let mut buf = Vec::new();

    // Reserve root directory
    let root_entries = groups.len();
    buf.resize(16 + root_entries * 8, 0);
    write_u16(&mut buf, 14, root_entries as u16);

    let mut type_dir_offsets = Vec::new();
    for (gi, (type_id, items)) in groups.iter().enumerate() {
        let dir_off = buf.len() as u32;
        type_dir_offsets.push(dir_off);
        let root_e = 16 + gi * 8;
        write_u32(&mut buf, root_e, *type_id);
        write_u32(&mut buf, root_e + 4, 0x8000_0000 | dir_off);

        buf.resize(buf.len() + 16 + items.len() * 8, 0);
        write_u16(&mut buf, dir_off as usize + 14, items.len() as u16);
    }

    let mut data_entry_slots: Vec<(usize, &[u8])> = Vec::new();
    for (gi, (_type_id, items)) in groups.iter().enumerate() {
        let type_dir_off = type_dir_offsets[gi] as usize;
        for (ii, (res_id, payload)) in items.iter().enumerate() {
            let lang_dir_off = buf.len() as u32;
            let name_e = type_dir_off + 16 + ii * 8;
            write_u32(&mut buf, name_e, *res_id);
            write_u32(&mut buf, name_e + 4, 0x8000_0000 | lang_dir_off);

            // Lang dir with 1 entry (0x0409 en-US)
            buf.resize(buf.len() + 16 + 8, 0);
            write_u16(&mut buf, lang_dir_off as usize + 14, 1);

            let data_entry_off = buf.len() as u32;
            write_u32(&mut buf, lang_dir_off as usize + 16, 0x0409);
            write_u32(&mut buf, lang_dir_off as usize + 20, data_entry_off);

            buf.resize(buf.len() + 16, 0);
            data_entry_slots.push((data_entry_off as usize, payload.as_slice()));
        }
    }

    for (entry_off, payload) in data_entry_slots {
        align_vec(&mut buf, 4);
        let payload_off = buf.len() as u32;
        buf.extend_from_slice(payload);
        write_u32(&mut buf, entry_off, base_rva + payload_off);
        write_u32(&mut buf, entry_off + 4, payload.len() as u32);
    }

    buf
}

fn align_up(val: usize, align: usize) -> usize {
    (val + align - 1) & !(align - 1)
}

fn align_vec(v: &mut Vec<u8>, align: usize) {
    let target = align_up(v.len(), align);
    v.resize(target, 0);
}

fn write_u16(buf: &mut [u8], off: usize, val: u16) {
    buf[off..off + 2].copy_from_slice(&val.to_le_bytes());
}

fn write_u32(buf: &mut [u8], off: usize, val: u32) {
    buf[off..off + 4].copy_from_slice(&val.to_le_bytes());
}

fn write_u64(buf: &mut [u8], off: usize, val: u64) {
    buf[off..off + 8].copy_from_slice(&val.to_le_bytes());
}
