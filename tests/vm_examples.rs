use std::fs;
#[test]
fn vm_examples() {
    let d = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("examples");
    let mut v: Vec<_> = fs::read_dir(&d).unwrap().filter_map(|e| e.ok()).map(|e| e.path())
        .filter(|p| p.extension().map(|x| x == "lsn").unwrap_or(false)).collect();
    v.sort();
    let mut ok = 0usize;
    for p in &v {
        let s = fs::read_to_string(p).unwrap();
        if let Err(e) = lisan::vm::VM::new().run_source(&s) {
            println!("VFAIL {}: {}", p.file_name().unwrap().to_string_lossy(), e);
        } else { ok += 1; }
    }
    println!("VM-ONLY {} of {} passed", ok, v.len());
}
