//! `LARP_MESH_LS32` over the title's own programs: `LARP_TEST_CONTAINERS` names a file that holds
//! console containers anywhere in it (a pipeline folder's `created-shaders.bin`). Ignored without it.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::through_memory_tests::containers;
use super::{HostShader, MeshLs32, TEST_MESH_LS32, lower, translate, translated_program, validator};
use crate::ShaderError;
use crate::dxbc::Container;
use crate::native::HwStage;

/// Every mesh program that translates also does with its 128 threads folded to four rounds of 32, and
/// what comes out passes Microsoft's validator. Run with `LARP_MESH_EXACT=0`: the fold takes the
/// declared counts alone. `LARP_TEST_HASHES=<hash>,..`: says of each whether it folds.
#[test]
#[ignore = "needs LARP_TEST_CONTAINERS"]
fn the_titles_mesh_programs_fold_to_one_wave() {
    let path = std::env::var_os("LARP_TEST_CONTAINERS").expect("LARP_TEST_CONTAINERS");
    let data = std::fs::read(path).expect("the file of containers");
    let all = containers(&data);
    let asked: Vec<String> = std::env::var("LARP_TEST_HASHES").unwrap_or_default().split(',').map(str::to_owned).collect();
    let next = AtomicUsize::new(0);
    let was_nvidia = super::host_nvidia();
    super::set_host_nvidia(true);
    let counts: Mutex<BTreeMap<String, usize>> = Mutex::default();
    let bad: Mutex<Vec<String>> = Mutex::default();
    std::thread::scope(|s| {
        for _ in 0..12 {
            s.spawn(|| {
                lower::TEST_HOST_WAVE32.set(Some(true));
                let mut v = validator::Validator::load(validator::Validator::default_path().as_deref()).expect("dxil.dll");
                while let Some(&bytes) = all.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let c = Container::parse(bytes).expect("parsed before");
                    let Ok(native) = translated_program(&c) else { continue };
                    if native.stage != HwStage::Ms {
                        continue;
                    }
                    let count = |what: &str| *counts.lock().unwrap().entry(what.to_owned()).or_insert(0) += 1;
                    let hash = blake3::hash(bytes).to_hex()[..16].to_owned();
                    TEST_MESH_LS32.set(Some(MeshLs32::Off));
                    let Ok(plain) = translate(bytes) else {
                        count("does not translate as it is");
                        continue;
                    };
                    TEST_MESH_LS32.set(Some(MeshLs32::All));
                    let folded = translate(bytes);
                    TEST_MESH_LS32.set(None);
                    let Ok(mut folded) = folded else {
                        bad.lock().unwrap().push(format!("{hash}: no longer translates"));
                        continue;
                    };
                    let did = folded.dxil != plain.dxil;
                    if asked.contains(&hash) {
                        println!("{hash}: {}", if did { "folds" } else { "STAYS at its threads" });
                    }
                    if !did {
                        count("stays");
                        continue;
                    }
                    match v.validate(&mut folded.dxil) {
                        Ok(_) => count("folds"),
                        Err(e) => bad.lock().unwrap().push(format!("{hash}: {e}")),
                    }
                }
            });
        }
    });
    super::set_host_nvidia(was_nvidia);
    println!("mesh programs: {:?}", counts.lock().unwrap());
    let bad = bad.into_inner().unwrap();
    assert!(bad.is_empty(), "{} programs, the first: {:#?}", bad.len(), &bad[..bad.len().min(5)]);
}

/// `LARP_TEST_DUMP=<folder>`: the programs `LARP_TEST_HASHES` names, each as the title gave it
/// (`<hash>.cdxil`) and as translated here for an NVIDIA card of 32-lane waves (`<hash>.dxil`), to
/// read without a game running. Containers from `LARP_TEST_CONTAINERS`, as above.
#[test]
#[ignore = "needs LARP_TEST_CONTAINERS, LARP_TEST_HASHES and LARP_TEST_DUMP"]
fn the_named_programs_are_written_out() {
    let path = std::env::var_os("LARP_TEST_CONTAINERS").expect("LARP_TEST_CONTAINERS");
    let out = std::path::PathBuf::from(std::env::var_os("LARP_TEST_DUMP").expect("LARP_TEST_DUMP"));
    let asked: Vec<String> = std::env::var("LARP_TEST_HASHES").expect("LARP_TEST_HASHES").split(',').map(str::to_owned).collect();
    let data = std::fs::read(path).expect("the file of containers");
    std::fs::create_dir_all(&out).expect("the folder");
    let was_nvidia = super::host_nvidia();
    super::set_host_nvidia(true);
    lower::TEST_HOST_WAVE32.set(Some(true));
    for bytes in containers(&data) {
        let hash = blake3::hash(bytes).to_hex()[..16].to_owned();
        if !asked.contains(&hash) {
            continue;
        }
        std::fs::write(out.join(format!("{hash}.cdxil")), bytes).expect("written");
        // LARP_TEST_STOCK=1: as a hand-written replacement's pipeline takes it, with no promoted bindings.
        let stock = std::env::var_os("LARP_TEST_STOCK").is_some_and(|v| v == "1");
        // LARP_TEST_QUAD=1: a pixel program's quad mask variant.
        let quad = std::env::var_os("LARP_TEST_QUAD").is_some_and(|v| v == "1");
        let make = || if quad { super::translate_quad_masked(bytes) } else { translate(bytes) };
        // LARP_TEST_STRIPS=heat_haze,dof,..: with these screen effects left out of the programs that have them.
        let left_out = std::env::var("LARP_TEST_STRIPS").unwrap_or_default();
        let strip = |name: &str| left_out.split(',').any(|s| s == name);
        let asked = super::Strips {
            vignette: strip("vignette"),
            gradient: strip("gradient"),
            dof: strip("dof"),
            heat_haze: strip("heat_haze"),
        };
        let strips = super::postfx_strips_for(bytes, asked);
        if asked.any() && !strips.any() {
            println!("{hash}: has none of these effects");
            continue;
        }
        let make = || super::with_postfx_strips(strips, make);
        let made = if stock { super::with_promote_cbvs_disabled(make) } else { make() };
        match made {
            Ok(host) => {
                std::fs::write(out.join(format!("{hash}.dxil")), &host.dxil).expect("written");
                // All that the host binds for it: `<hash>.like` holds the fingerprint larp-gpu compares
                // (`shader_replace::fingerprint`), `<hash>.host` the same to read.
                let mut binds = host;
                binds.dxil = Vec::new();
                let text = format!("{binds:?}");
                std::fs::write(out.join(format!("{hash}.like")), &blake3::hash(text.as_bytes()).to_hex()[..32]).expect("written");
                std::fs::write(out.join(format!("{hash}.host")), text).expect("written");
            }
            Err(e) => println!("{hash}: does not translate ({e})"),
        }
        println!("{hash}: written");
    }
    lower::TEST_HOST_WAVE32.set(None);
    super::set_host_nvidia(was_nvidia);
}

/// The mesh and pixel programs that are joined with each other, as `larp-gpu` has them made:
/// `LARP_TEST_PAIRS=<mesh hash>:<pixel hash>:<pixel|quad>,..`. The mesh half goes to `mesh/<its hash changed by
/// the pair's link key>`, the pixel half to `pixel/<hash>` or `quad/<hash>`, each with `.like` and `.host` as above.
#[test]
#[ignore = "needs LARP_TEST_CONTAINERS, LARP_TEST_PAIRS and LARP_TEST_DUMP"]
fn the_joined_pairs_are_written_out() {
    let data = std::fs::read(std::env::var_os("LARP_TEST_CONTAINERS").expect("LARP_TEST_CONTAINERS")).expect("the containers");
    let out = std::path::PathBuf::from(std::env::var_os("LARP_TEST_DUMP").expect("LARP_TEST_DUMP"));
    let lean = std::env::var_os("LARP_TEST_STOCK").is_some_and(|v| v == "1");
    let asked = std::env::var("LARP_TEST_PAIRS").expect("LARP_TEST_PAIRS");
    let pairs: Vec<Vec<&str>> = asked.split(',').map(|pair| pair.split(':').collect()).collect();
    let wanted: std::collections::HashSet<&str> = pairs.iter().flat_map(|pair| pair[..2].iter().copied()).collect();
    let mut found = std::collections::HashMap::new();
    for bytes in containers(&data) {
        let hash = blake3::hash(bytes).to_hex()[..16].to_owned();
        if wanted.contains(hash.as_str()) {
            found.insert(hash, bytes);
        }
    }
    for half in ["mesh", "pixel", "quad"] {
        std::fs::create_dir_all(out.join(half)).expect("the folder");
    }
    let write = |half: &str, name: &str, host: HostShader| {
        std::fs::write(out.join(half).join(format!("{name}.dxil")), &host.dxil).expect("written");
        let mut binds = host;
        binds.dxil = Vec::new();
        let text = format!("{binds:?}");
        std::fs::write(out.join(half).join(format!("{name}.like")), &blake3::hash(text.as_bytes()).to_hex()[..32]).expect("written");
        std::fs::write(out.join(half).join(format!("{name}.host")), text).expect("written");
    };
    let was_nvidia = super::host_nvidia();
    super::set_host_nvidia(true);
    lower::TEST_HOST_WAVE32.set(Some(true));
    let made = |f: &dyn Fn() -> Result<HostShader, ShaderError>| if lean { super::with_promote_cbvs_disabled(f) } else { f() };
    for pair in &pairs {
        let (Some(&mesh), Some(&pixel), quad) = (found.get(pair[0]), found.get(pair[1]), pair[2] == "quad") else {
            println!("{}: not in the file", pair.join(":"));
            continue;
        };
        let alone = made(&|| translate(mesh)).and_then(|m| {
            made(&|| if quad { super::translate_quad_masked(pixel) } else { translate(pixel) }).map(|p| (m, p))
        });
        let joined = alone.and_then(|(m, p)| {
            let key = super::link_key(mesh, &p.dxil)?;
            Ok((key, super::link_mesh(mesh, &m.dxil, &p.dxil, lean)?, super::link_pixel(pixel, quad, lean)?))
        });
        match joined {
            Ok((key, Some(m), p)) => {
                let name = format!("{:016x}", u64::from_str_radix(pair[0], 16).expect("a hash") ^ key);
                write("mesh", &name, m);
                write(pair[2], pair[1], p);
                println!("{}: joined as {name}", pair.join(":"));
            }
            Ok((_, None, _)) => println!("{}: not joined", pair.join(":")),
            Err(e) => println!("{}: does not join ({e})", pair.join(":")),
        }
    }
    lower::TEST_HOST_WAVE32.set(None);
    super::set_host_nvidia(was_nvidia);
}
