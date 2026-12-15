//! Platform release checks before an executable enters the release archive.
use crate::installation::MAX_BINARY;
use object::read::{
    elf::{Dyn, ElfFile64, ProgramHeader},
    macho::{LoadCommandVariant, MachOFile64},
};
use object::{LittleEndian as Le, elf, macho};
use std::{
    fs::File,
    io::{self, Read},
    path::Path,
};

fn elf_image(data: &[u8]) -> Option<()> {
    let file = ElfFile64::<Le>::parse(data).ok()?;
    let head = file.elf_header();
    if head.e_machine.get(Le) != elf::EM_X86_64
        || !matches!(head.e_type.get(Le), elf::ET_EXEC | elf::ET_DYN)
    {
        return None;
    }
    let mut interpreters = 0;
    for segment in file.elf_program_headers() {
        if segment.p_type(Le) == elf::PT_INTERP {
            interpreters += 1;
            let path = segment.data(Le, data).ok()?;
            if path != b"/lib64/ld-linux-x86-64.so.2\0"
                && path != b"/lib/x86_64-linux-gnu/ld-linux-x86-64.so.2\0"
            {
                return None;
            }
        }
    }
    if interpreters != 1 {
        return None;
    }
    let sections = file.elf_section_table();
    let (dyns, strings) = sections.dynamic(Le, data).ok()??;
    let strings = sections.strings(Le, data, strings).ok()?;
    for d in dyns {
        match d.d_tag(Le) {
            elf::DT_NEEDED => {
                let offset = u32::try_from(d.d_val(Le)).ok()?;
                if !matches!(
                    strings.get(offset).ok()?,
                    b"libc.so.6"
                        | b"libpthread.so.0"
                        | b"libdl.so.2"
                        | b"libm.so.6"
                        | b"librt.so.1"
                        | b"ld-linux-x86-64.so.2"
                ) {
                    return None;
                }
            }
            elf::DT_RPATH | elf::DT_RUNPATH => return None,
            _ => {}
        }
    }
    Some(())
}
fn components(version: &str) -> Option<[u64; 3]> {
    let mut fields = version.split('.');
    let number = |p: &str| {
        if p.is_empty()
            || !p.bytes().all(|b| b.is_ascii_digit())
            || (p.len() > 1 && p.starts_with('0'))
        {
            return None;
        }
        p.parse().ok()
    };
    let v = [
        number(fields.next()?)?,
        number(fields.next()?)?,
        match fields.next() {
            Some(p) => number(p)?,
            None => 0,
        },
    ];
    (fields.next().is_none()).then_some(v)
}
fn macho_image(data: &[u8], minimum: &str) -> Option<()> {
    let file = MachOFile64::<Le>::parse(data).ok()?;
    let header = file.macho_header();
    if header.cputype.get(Le) != macho::CPU_TYPE_ARM64
        || header.filetype.get(Le) != macho::MH_EXECUTE
    {
        return None;
    }
    let bound = components(minimum)?;
    let mut found = false;
    let mut commands = file.macho_load_commands().ok()?;
    while let Some(cmd) = commands.next().ok()? {
        let version = match cmd.variant().ok()? {
            LoadCommandVariant::Dylib(d) => {
                let path = cmd.string(Le, d.dylib.name).ok()?;
                if !path.starts_with(b"/usr/lib/") && !path.starts_with(b"/System/Library/") {
                    return None;
                };
                continue;
            }
            LoadCommandVariant::Rpath(_) => return None,
            LoadCommandVariant::BuildVersion(v) => {
                if v.platform.get(Le) != macho::PLATFORM_MACOS {
                    return None;
                }
                v.minos.get(Le)
            }
            LoadCommandVariant::VersionMin(v) if cmd.cmd() == macho::LC_VERSION_MIN_MACOSX => {
                v.version.get(Le)
            }
            _ => continue,
        };
        found = true;
        let target = [
            u64::from(version >> 16),
            u64::from(version >> 8 & 255),
            u64::from(version & 255),
        ];
        if target > bound {
            return None;
        }
    }
    found.then_some(())
}
pub(crate) fn check(path: &Path, minimum: &[u8]) -> io::Result<Vec<u8>> {
    let mut data = Vec::new();
    File::open(path)?
        .take(MAX_BINARY + 1)
        .read_to_end(&mut data)?;
    let valid = if data.len() as u64 > MAX_BINARY {
        None
    } else if minimum.is_empty() {
        elf_image(&data)
    } else {
        std::str::from_utf8(minimum)
            .ok()
            .and_then(|v| macho_image(&data, v))
    };
    valid
        .map(|_| vec![])
        .ok_or(io::ErrorKind::InvalidData.into())
}
