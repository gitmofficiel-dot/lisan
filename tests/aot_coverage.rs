use std::fs;
#[test]
fn aot_coverage() {
    let d = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("examples");
    let mut v: Vec<_> = fs::read_dir(&d).unwrap().filter_map(|e| e.ok()).map(|e| e.path())
        .filter(|p| p.extension().map(|x| x == "lsn").unwrap_or(false)).collect();
    v.sort();
    let mut ok = 0usize;
    for p in &v {
        match lisan::native::emit_file(p) {
            Ok(_) => ok += 1,
            Err(e) => println!("AOTFAIL {}: {}", p.file_name().unwrap().to_string_lossy(), e),
        }
    }
    println!("AOT {}/{} emit LLVM IR", ok, v.len());
}
