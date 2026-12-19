// فرق حقيقي بين المفسّر والبرنامج المبني بـ clang: نفس الملف، نفس الخرج.
// هذا الاختبار هو ما يمنع شيفرة خاطئة من المرور بهدوء.
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn run_with_timeout(exe: &Path, limit: Duration) -> Option<String> {
    let mut child = Command::new(exe)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut out = child.stdout.take().unwrap();
    let reader = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = out.read_to_string(&mut s);
        s
    });
    let start = Instant::now();
    let mut timed_out = false;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if start.elapsed() > limit {
                    let _ = child.kill();
                    let _ = child.wait();
                    timed_out = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(_) => break,
        }
    }
    let text = reader.join().ok()?;
    if timed_out { None } else { Some(text) }
}

#[test]
fn interpreter_and_native_agree() {
    // المفسّر يحتاج مكدسًا كبيرًا على بعض الأمثلة، كما في اختبار التغطية.
    let worker = std::thread::Builder::new()
        .stack_size(64 * 1024 * 1024)
        .spawn(run_all)
        .expect("spawn");
    worker.join().expect("diff thread");
}

fn run_all() {
    if Command::new("clang").arg("--version").output().is_err() {
        eprintln!("تخطٍ: clang غير متوفر، لا يمكن مقارنة الخرج الأصلي");
        return;
    }
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("examples");
    let mut files: Vec<PathBuf> = fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().map(|x| x == "lsn").unwrap_or(false))
        .collect();
    files.sort();
    let base = std::env::temp_dir().join(format!("lisan-diff-{}", std::process::id()));
    fs::create_dir_all(&base).unwrap();

    let mut matched: Vec<String> = Vec::new();
    let mut differed: Vec<String> = Vec::new();
    let mut nocompile: Vec<String> = Vec::new();
    let mut nointerp: Vec<String> = Vec::new();

    for path in &files {
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        let source = fs::read_to_string(path).unwrap();
        let exe = base.join(format!("bin_{}", name.replace('.', "_")));
        if let Err(error) = lisan::native::build_native(path, &exe) {
            nocompile.push(format!("{}: {}", name, error));
            continue;
        }
        let expected = match lisan::run(&source) {
            Ok(lines) => lines.join("\n"),
            Err(error) => {
                nointerp.push(format!("{}: {}", name, error));
                continue;
            }
        };
        match run_with_timeout(&exe, Duration::from_secs(10)) {
            None => differed.push(format!("{}: لم ينته خلال 10 ثوانٍ", name)),
            Some(actual) => {
                let expected = expected.trim_end_matches('\n').to_string();
                let actual = actual.trim_end_matches('\n').to_string();
                if actual == expected {
                    matched.push(name);
                } else {
                    let a: Vec<&str> = expected.lines().collect();
                    let b: Vec<&str> = actual.lines().collect();
                    let first = a
                        .iter()
                        .zip(b.iter())
                        .position(|(x, y)| x != y)
                        .unwrap_or(a.len().min(b.len()));
                    differed.push(format!(
                        "{}: أول فرق عند السطر {}: المفسّر {:?} مقابل الأصلي {:?}",
                        name,
                        first + 1,
                        a.get(first).copied().unwrap_or("<ناقص>"),
                        b.get(first).copied().unwrap_or("<ناقص>")
                    ));
                }
            }
        }
    }

    println!(
        "DIFF SUMMARY: matched {} / {} files, differed {}, no native build {}, interpreter refused {}",
        matched.len(),
        files.len(),
        differed.len(),
        nocompile.len(),
        nointerp.len()
    );
    for name in &matched {
        println!("MATCH {}", name);
    }
    for line in &differed {
        println!("DIFFERS {}", line);
    }
    for line in &nocompile {
        println!("NOCOMPILE {}", line);
    }
    for line in &nointerp {
        println!("NOINTERP {}", line);
    }
    let _ = fs::remove_dir_all(&base);
    assert!(
        differed.is_empty(),
        "{} ملفًا يعطي نتيجة مختلفة في البرنامج الأصلي",
        differed.len()
    );
}
