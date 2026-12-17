use std::{env, fs, path::PathBuf};

/// The replacements Beer no longer ships (`RETIRED` in
/// crates/beer-gpu/src/shader_replace.rs), read as scripts/build-release.ps1
/// reads them, so the launcher does not expect what the release leaves out.
fn retired_shaders(source: &str) -> Vec<String> {
    let code: String = source.lines().map(|line| line.split("//").next().unwrap_or("")).collect::<Vec<_>>().join("\n");
    let starts: Vec<usize> = code.match_indices("const RETIRED: &[&str] = &[").map(|(at, _)| at).collect();
    assert_eq!(starts.len(), 1, "expected one RETIRED shader list in shader_replace.rs");
    let body = &code[starts[0] + "const RETIRED: &[&str] = &[".len()..];
    let body = &body[..body.find("];").expect("the RETIRED shader list in shader_replace.rs has no end")];
    let names: Vec<String> = body
        .split(',')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .map(|entry| {
            let name = entry.strip_prefix('"').and_then(|e| e.strip_suffix('"')).unwrap_or("");
            let (hash, stage) = name.split_once('.').unwrap_or(("", ""));
            assert!(
                hash.len() == 16
                    && hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
                    && matches!(stage, "compute" | "pixel" | "vertex" | "mesh"),
                "invalid RETIRED shader entry in shader_replace.rs: {entry}"
            );
            name.to_owned()
        })
        .collect();
    assert!(!names.is_empty(), "the RETIRED shader list in shader_replace.rs is empty");
    names
}

fn emit_shipped_shaders() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let shaders_dir = manifest_dir.join("../../shaders/replace");
    println!("cargo:rerun-if-changed={}", shaders_dir.display());
    let retired_rs = manifest_dir.join("../../crates/beer-gpu/src/shader_replace.rs");
    println!("cargo:rerun-if-changed={}", retired_rs.display());
    let retired = retired_shaders(&fs::read_to_string(&retired_rs).expect("reading crates/beer-gpu/src/shader_replace.rs"));

    let mut names: Vec<String> = Vec::new();
    if let Ok(entries) = fs::read_dir(&shaders_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
                continue;
            };
            // Left out of the release as scripts/build-release.ps1 leaves them out.
            let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("").to_ascii_lowercase();
            if retired.contains(&stem) {
                continue;
            }
            let shipped = match ext.to_ascii_lowercase().as_str() {
                "hlsl" => path.with_extension("dxil"),
                "views" | "interface" | "cbvs" | "srvs" | "tsrvs" | "tuavs" => path,
                _ => continue,
            };
            if let Some(name) = shipped.file_name().and_then(|n| n.to_str()) {
                names.push(name.to_ascii_lowercase());
            }
        }
    }
    names.sort();
    names.dedup();

    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let mut code = String::from("pub(crate) const SHIPPED_SHADERS: &[&str] = &[\n");
    for name in &names {
        code.push_str(&format!("    {name:?},\n"));
    }
    code.push_str("];\n");
    code.push_str("pub(crate) const RETIRED_SHADERS: &[&str] = &[\n");
    for name in &retired {
        code.push_str(&format!("    {name:?},\n"));
    }
    code.push_str("];\n");
    fs::write(out_dir.join("shipped_shaders.rs"), code).unwrap();
}

/// `source` without comments and with each run of whitespace one space,
/// exactly as the shader cache reads its translator's sources
/// (`hash_source_normalized` in crates/beer-gpu/src/shader_cache.rs): a
/// change it ignores never counts as a new translator here.
fn normalized(source: &str) -> Vec<u8> {
    let bytes = source.as_bytes();
    let mut norm = Vec::with_capacity(bytes.len());
    let mut i = 0;
    let (mut in_str, mut in_char, mut block_depth, mut last_ws) = (false, false, 0usize, true);
    while i < bytes.len() {
        let b = bytes[i];
        if block_depth > 0 {
            if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
                block_depth += 1;
                i += 2;
            } else if b == b'*' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                block_depth -= 1;
                i += 2;
                if block_depth == 0 && !last_ws {
                    norm.push(b' ');
                    last_ws = true;
                }
            } else {
                i += 1;
            }
            continue;
        }
        if in_str || in_char {
            norm.push(b);
            if b == b'\\' && i + 1 < bytes.len() {
                norm.push(bytes[i + 1]);
                i += 2;
                continue;
            }
            if in_str && b == b'"' {
                in_str = false;
            } else if in_char && b == b'\'' {
                in_char = false;
            }
            last_ws = false;
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            block_depth = 1;
            i += 2;
            continue;
        }
        if b.is_ascii_whitespace() {
            if !last_ws {
                norm.push(b' ');
                last_ws = true;
            }
            i += 1;
            continue;
        }
        if b == b'"' {
            in_str = true;
        } else if b == b'\'' && i + 2 < bytes.len() && (bytes[i + 1] == b'\\' || bytes[i + 2] == b'\'') {
            in_char = true;
        }
        norm.push(b);
        last_ws = false;
        i += 1;
    }
    while norm.last() == Some(&b' ') {
        norm.pop();
    }
    norm
}

/// `SHADER_TRANSLATOR`: a digest of the shader translator's sources (the
/// files of `beer_shader::sources` and the shader cache's own), the part of
/// the shader cache's key a Beer version sets. Two versions with the same
/// digest share one shader cache; a new digest means a new cache.
fn emit_shader_translator() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let shader_src = manifest_dir.join("../../crates/beer-shader/src");
    let lib = shader_src.join("lib.rs");
    println!("cargo:rerun-if-changed={}", lib.display());
    let lib_text = fs::read_to_string(&lib).expect("reading crates/beer-shader/src/lib.rs");
    let start = lib_text.find("pub fn sources()").expect("beer_shader::sources in lib.rs");
    // The list after the body's opening brace (the return type has brackets too).
    let body = &lib_text[start + lib_text[start..].find('{').expect("beer_shader::sources' body")..];
    let list = &body[..body.find(']').expect("the end of beer_shader::sources")];
    let mut files: Vec<PathBuf> = list
        .split("include_str!(\"")
        .skip(1)
        .map(|rest| shader_src.join(&rest[..rest.find('"').expect("an include_str! path")]))
        .collect();
    assert!(files.len() > 10, "beer_shader::sources lists too few files");
    files.push(manifest_dir.join("../../crates/beer-gpu/src/shader_cache.rs"));
    // FNV-1a, 64 bits: only a change is looked for.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut feed = |bytes: &[u8]| {
        for &b in bytes {
            hash ^= u64::from(b);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    };
    for file in &files {
        println!("cargo:rerun-if-changed={}", file.display());
        let norm = normalized(&fs::read_to_string(file).unwrap_or_else(|e| panic!("reading {}: {e}", file.display())));
        feed(&(norm.len() as u64).to_le_bytes());
        feed(&norm);
    }
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    fs::write(
        out_dir.join("shader_translator.rs"),
        format!("/// The shader translator this launcher's Beer runs (build.rs).\npub const SHADER_TRANSLATOR: &str = \"{hash:016x}\";\n"),
    )
    .unwrap();
}

fn main() {
    println!("cargo:rerun-if-changed=icons/icon.ico");
    // Release identity checked by scripts/build-release.ps1 (see apps/beer/build.rs).
    println!("cargo:rerun-if-env-changed=BEER_BUILD_ID");
    let id = env::var("BEER_BUILD_ID").ok().filter(|v| !v.is_empty());
    println!("cargo:rustc-env=BEER_BUILD_ID={}", id.as_deref().unwrap_or("dev"));
    emit_shipped_shaders();
    emit_shader_translator();
    tauri_build::build();
}
