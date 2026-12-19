use std::{env, error::Error, fs, path::Path, path::PathBuf};

fn main() -> Result<(), Box<dyn Error>> {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let manifest = manifest_dir.join("fi-tray.manifest");
    println!("cargo::rerun-if-changed={}", manifest.display());
    println!("cargo::rustc-link-arg=/MANIFEST:EMBED");
    println!("cargo::rustc-link-arg=/MANIFESTINPUT:{}", manifest.display());

    embed_resources(&manifest_dir)?;

    if env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        configure_portable_vcruntime()?;
        println!("cargo::rustc-link-arg-bin=fi-tray=/MERGE:.pdata=.rdata");
        println!("cargo::rustc-link-arg-bin=fi-tray=/OPT:REF");
        println!("cargo::rustc-link-arg-bin=fi-tray=/OPT:ICF");
        println!("cargo::rustc-link-arg-bin=fi-tray=/DEBUG:NONE");
        println!("cargo::rustc-link-arg-bin=fi-tray=/NOCOFFGRPINFO");
    }

    Ok(())
}

fn embed_resources(manifest_dir: &Path) -> Result<(), Box<dyn Error>> {
    let ico_path = manifest_dir.join("fi-tray.ico");
    println!("cargo::rerun-if-changed={}", ico_path.display());
    let ico = fs::read(&ico_path)?;
    let (header, entries) = ico.split_at_checked(6).ok_or("missing ICO header")?;
    let [0, 0, 1, 0, lo, hi] = *header else {
        return Err("invalid ICO header".into());
    };
    let count = u16::from_le_bytes([lo, hi]);
    if count == 0 {
        return Err("empty ICO directory".into());
    }

    let mut res = Vec::new();
    record(&mut res, 0, 0, &[]);
    let mut group = header.to_vec();
    let mut directory = entries.as_chunks::<16>().0.iter();
    for id in 1..=count {
        let entry = directory.next().ok_or("incomplete ICO directory")?;
        let (metadata, offset) = entry.split_at_checked(12).ok_or("invalid ICO entry")?;
        let len_bytes: [u8; 4] = metadata.get(8..12).ok_or("missing ICO length")?.try_into()?;
        let len = u32::from_le_bytes(len_bytes) as usize;
        let start = u32::from_le_bytes(offset.try_into()?) as usize;
        let end = start.checked_add(len).ok_or("ICO length overflow")?;
        let image = ico.get(start..end).ok_or("ICO image outside file")?;
        record(&mut res, 3, id, image);
        group.extend_from_slice(metadata);
        group.extend_from_slice(&id.to_le_bytes());
    }
    record(&mut res, 14, 1, &group);
    record(&mut res, 16, 1, &version_info());

    let out = PathBuf::from(env::var_os("OUT_DIR").ok_or("missing OUT_DIR")?).join("resources.res");
    fs::write(&out, res)?;
    println!("cargo::rustc-link-arg-bin=fi-tray={}", out.display());
    Ok(())
}

fn version_info() -> Vec<u8> {
    let major: u32 = env!("CARGO_PKG_VERSION_MAJOR").parse().unwrap_or(0);
    let minor: u32 = env!("CARGO_PKG_VERSION_MINOR").parse().unwrap_or(0);
    let patch: u32 = env!("CARGO_PKG_VERSION_PATCH").parse().unwrap_or(0);
    let ver_ms = (major << 16) | minor;
    let ver_ls = patch << 16;

    let mut fixed = Vec::with_capacity(52);
    for word in [
        0xFEEF_04BDu32,
        0x0001_0000,
        ver_ms,
        ver_ls,
        ver_ms,
        ver_ls,
        0x0000_003F,
        0,
        0x0004_0004,
        0x0000_0001,
        0,
        0,
        0,
    ] {
        fixed.extend_from_slice(&word.to_le_bytes());
    }

    let strings = [
        ("FileDescription", env!("CARGO_PKG_DESCRIPTION")),
        ("FileVersion", env!("CARGO_PKG_VERSION")),
        ("InternalName", env!("CARGO_PKG_NAME")),
        ("OriginalFilename", "fi-tray.exe"),
        ("ProductName", env!("CARGO_PKG_NAME")),
        ("ProductVersion", env!("CARGO_PKG_VERSION")),
        (
            "LegalCopyright",
            "Copyright (c) 2026 Alfi Maulana Akbar; portions adapted from Argus (AGPL-3.0-or-later)",
        ),
    ]
    .into_iter()
    .map(|(k, v)| ver_string(k, v))
    .collect::<Vec<_>>();

    let table = ver_block("040904B0", 1, 0, &[], &strings);
    let sfi = ver_block("StringFileInfo", 1, 0, &[], &[table]);
    let var = ver_block("Translation", 0, 4, &[0x09, 0x04, 0xB0, 0x04], &[]);
    let vfi = ver_block("VarFileInfo", 1, 0, &[], &[var]);
    ver_block("VS_VERSION_INFO", 0, fixed.len() as u16, &fixed, &[sfi, vfi])
}

fn ver_string(key: &str, value: &str) -> Vec<u8> {
    let mut wide = Vec::new();
    for unit in value.encode_utf16().chain(std::iter::once(0)) {
        wide.extend_from_slice(&unit.to_le_bytes());
    }
    ver_block(key, 1, (wide.len() / 2) as u16, &wide, &[])
}

fn ver_block(key: &str, value_type: u16, value_len: u16, value: &[u8], children: &[Vec<u8>]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&value_len.to_le_bytes());
    out.extend_from_slice(&value_type.to_le_bytes());
    for unit in key.encode_utf16().chain(std::iter::once(0)) {
        out.extend_from_slice(&unit.to_le_bytes());
    }
    out.resize(out.len().next_multiple_of(4), 0);
    out.extend_from_slice(value);
    for child in children {
        out.resize(out.len().next_multiple_of(4), 0);
        out.extend_from_slice(child);
    }
    let len = (out.len() as u16).to_le_bytes();
    if let Some(slot) = out.get_mut(0..2) {
        slot.copy_from_slice(&len);
    }
    out
}

fn record(out: &mut Vec<u8>, kind: u16, id: u16, bytes: &[u8]) {
    for word in [
        bytes.len() as u32,
        32,
        (kind as u32) << 16 | 0xffff,
        (id as u32) << 16 | 0xffff,
        0,
        0,
        0,
        0,
    ] {
        out.extend_from_slice(&word.to_le_bytes());
    }
    out.extend_from_slice(bytes);
    out.resize(out.len().next_multiple_of(4), 0);
}

fn configure_portable_vcruntime() -> Result<(), Box<dyn Error>> {
    let machine: &[u8] = match env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("x86_64") => &[0x64, 0x86],
        Ok("aarch64") => &[0x64, 0xAA],
        Ok("x86") => &[0x4C, 0x01],
        _ => return Ok(()),
    };
    let empty_object: &[u8] = &[
        1, 0, 94, 3, 96, 98, 60, 0, 0, 0, 1, 0, 0, 0, 0, 0, 132, 1, 46, 100, 114, 101, 99, 116, 118, 101, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 0, 0, 60, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 10, 16, 0, 46, 100, 114, 101, 99,
        116, 118, 101, 0, 0, 0, 0, 1, 0, 0, 0, 3, 0, 4, 0, 0, 0,
    ];
    let out_dir = env::var("OUT_DIR")?;
    let lib = Path::new(&out_dir).join("msvcrt.lib");
    fs::write(&lib, [machine, empty_object].concat())?;
    println!("cargo::rustc-link-search=native={out_dir}");

    for lib in [
        "libvcruntimed.lib",
        "vcruntime.lib",
        "vcruntimed.lib",
        "libcmtd.lib",
        "msvcrt.lib",
        "msvcrtd.lib",
        "libucrt.lib",
        "libucrtd.lib",
    ] {
        println!("cargo::rustc-link-arg=/NODEFAULTLIB:{lib}");
    }
    for lib in ["libcmt.lib", "libvcruntime.lib", "ucrt.lib"] {
        println!("cargo::rustc-link-arg=/DEFAULTLIB:{lib}");
    }
    println!("cargo::rustc-link-arg=/DEPENDENTLOADFLAG:0x800");
    Ok(())
}
