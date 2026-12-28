//! Puts the logo into the exe as Windows icon resource 1. Written by hand as a COFF object,
//! because the GNU toolchain comes without a resource compiler.
const SIZES: [u32; 6] = [16, 24, 32, 48, 64, 256];
const RT_ICON: u32 = 3;
const RT_GROUP_ICON: u32 = 14;

fn put(out: &mut Vec<u8>, values: &[u32]) { for v in values { out.extend(v.to_le_bytes()); } }
fn put16(out: &mut Vec<u8>, values: &[u16]) { for v in values { out.extend(v.to_le_bytes()); } }

/// A resource directory: (id, offset) entries; the top bit marks an offset to another directory.
fn dir(out: &mut Vec<u8>, entries: &[(u32, u32)]) {
    put(out, &[0, 0, 0]);
    put16(out, &[0, entries.len() as u16]);
    for &(id, at) in entries { put(out, &[id, at]); }
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/icon");
    let mut blobs: Vec<Vec<u8>> = SIZES.iter().map(|n| std::fs::read(format!("assets/icon/{n}.png")).unwrap()).collect();
    let mut group = vec![];
    put16(&mut group, &[0, 1, SIZES.len() as u16]);
    for (i, n) in SIZES.iter().enumerate() {
        group.extend([*n as u8, *n as u8, 0, 0]); // 256 is stored as 0
        put16(&mut group, &[1, 32]);
        put(&mut group, &[blobs[i].len() as u32]);
        put16(&mut group, &[i as u16 + 1]);
    }
    blobs.push(group);

    // Type -> id -> language -> data entry -> data
    const SUB: u32 = 1 << 31;
    let icons = SIZES.len() as u32;
    let group_dir = 32 + 16 + 8 * icons;
    let langs = group_dir + 24;
    let entries = langs + 24 * (icons + 1);
    let mut data = entries + 16 * (icons + 1);
    let mut s = vec![];
    dir(&mut s, &[(RT_ICON, SUB | 32), (RT_GROUP_ICON, SUB | group_dir)]);
    dir(&mut s, &(0..icons).map(|i| (i + 1, SUB | (langs + 24 * i))).collect::<Vec<_>>());
    dir(&mut s, &[(1, SUB | (langs + 24 * icons))]);
    for i in 0..=icons { dir(&mut s, &[(0, entries + 16 * i)]); }
    for b in &blobs {
        put(&mut s, &[data, b.len() as u32, 0, 0]);
        data += (b.len() as u32).next_multiple_of(4);
    }
    for b in &blobs { s.extend(b); s.resize(s.len().next_multiple_of(4), 0); }
    assert_eq!(s.len() as u32, data);

    let (size, relocs) = (s.len() as u32, icons + 1);
    let mut o = vec![];
    put16(&mut o, &[0x8664, 1]); // x64, one section
    put(&mut o, &[0, 60 + size + 10 * relocs, 1]);
    put16(&mut o, &[0, 0]);
    o.extend(b".rsrc\0\0\0");
    put(&mut o, &[0, 0, size, 60, 60 + size, 0]);
    put16(&mut o, &[relocs as u16, 0]);
    put(&mut o, &[0x4030_0040]); // readable data, 4-byte aligned
    o.extend(s);
    for i in 0..relocs { put(&mut o, &[entries + 16 * i, 0]); put16(&mut o, &[3]); } // ADDR32NB: image-relative
    o.extend(b".rsrc\0\0\0");
    put(&mut o, &[0]);
    put16(&mut o, &[1, 0]);
    o.extend([3, 0]); // static symbol
    put(&mut o, &[4]); // empty string table

    let path = format!("{}/icon.o", std::env::var("OUT_DIR").unwrap());
    std::fs::write(&path, o).unwrap();
    println!("cargo:rustc-link-arg={path}");
}
