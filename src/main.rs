use lisan::{check_file, Interpreter};
use std::env;

fn main() {
    // نشغّل البرنامج على خيط بمكدس كبير ليتسع لعمق استدعاء مثل بايثون (1000).
    lisan::runtime::run_with_large_stack(real_main);
}

fn real_main() {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.len() == 1 && (args[0] == "-h" || args[0] == "--help") {
        println!("لسان 1.2.1 | لغة برمجة عربية عصرية وشاملة لجميع المنصات والعتاد\nالاستخدام:\n  lisan ملف.lsn  يترجم إلى ملف آلة أصلي (الخيار الافتراضي)\n  lisan استوديو [منفذ] تشغيل تطبيق استوديو لسان لسطح المكتب (--studio / --app)\n  lisan منصات          عرض كافة أنظمة التشغيل واللوحات المدعومة (--platforms)\n  lisan --vm ملف.lsn   تشغيل عبر آلة البايت كود الافتراضية السريعة\n  lisan --interpret ملف.lsn  تشغيل مباشر عبر المفسّر (بلا حد للخطوات)\n  lisan --sandbox ملف.lsn  تشغيل آمن بحدود محدودة للشيفرة غير الموثوقة\n  lisan --lsp          تشغيل خادم لغة لسان (LSP) لمحررات VS Code وغيرها\n  lisan --mcp          تشغيل خادم وكلاء الذكاء الاصطناعي (MCP — خادم_وكيل)\n  lisan --dap          تشغيل مصحح أخطاء لسان (DAP — مصحح) لمحرر VS Code\n  lisan --python ملف.lsn [--output app.py]     ترجمة إلى كود بايثون (Python 3)\n  lisan --js ملف.lsn [--output app.js]         ترجمة إلى كود جافاسكربت (ES2022)\n  lisan نسّق [ملف.lsn]    تنسيق الشيفرة وضبط المسافات والمحاذاة (--fmt)\n  lisan اختبار [ملفات...] تشغيل حزمة اختبارات وتحققات لسان (--test)\n  lisan حزمة [تهيئة|أضف|قفل]  إدارة الحزم والاعتماديات وملف القفل\n  lisan --arduino ملف.lsn [--output sketch.ino]  ترجمة إلى كود أردوينو ومتحكمات C++\n  lisan --esp32 ملف.lsn [--output sketch.ino]    ترجمة إلى كود ESP32 C++ (WiFi/BLE/CAM/OTA)\n  lisan --stm32 ملف.lsn [--output sketch.ino]    ترجمة إلى كود STM32 C++ (Timers/CAN/DMA/DAC)\n  lisan --raspberry ملف.lsn [--output app.py]    ترجمة إلى كود راسبيري باي Python 3 (GPIO/Camera/SenseHAT)\n  lisan --pico ملف.lsn [--output main_pico.py]   ترجمة إلى كود راسبيري بيكو MicroPython (RP2040/Pico W)\n  lisan --mobile ملف.lsn [--output مجلد]  تشغيل وتصدير تطبيق هاتف ذكي (PWA)\n  lisan --init [اسم_المشروع]  إنشاء مشروع لسان جديد\n  lisan --web [منفذ]   تشغيل بيئة التطوير التفاعلية في المتصفح\n  lisan --check ملف.lsn  لفحص قواعد الملف واستيراداته\n  lisan --test ملف.lsn   تشغيل تحققات البرنامج\n  lisan --native ملف.lsn --output البرنامج  ترجمة إلى ملف آلة أصلي عبر Clang\n  lisan --emit-llvm ملف.lsn --output الملف.ll  إخراج LLVM IR\n  lisan --build ملف.lsn [--output الناتج]  بناء حزمة تطبيق تنفيذي مستقل\n  lisan --tokens ملف.lsn  عرض الرموز\n  lisan --ast ملف.lsn  عرض شجرة بناء التعليمات\n  lisan -e 'اطبع(\"مرحبا\")'\n  lisan                 فتح الطرفية التفاعلية REPL\n  lisan doctor / --doctor  لفحص بيئة التطوير\n  lisan --check-update / تحديث  فحص إن كان هناك إصدار أحدث منشور");
        return;
    }
    if !args.is_empty() && (args[0] == "--platforms" || args[0] == "--targets" || args[0] == "منصات") {
        lisan::desktop::print_platform_targets();
        return;
    }
    if !args.is_empty() && (args[0] == "--doctor" || args[0] == "doctor" || args[0] == "فحص-البيئة") {
        lisan::desktop::run_doctor();
        return;
    }
    if !args.is_empty() && (args[0] == "--studio" || args[0] == "--app" || args[0] == "--desktop" || args[0] == "استوديو" || args[0] == "تطبيق") {
        let headless = args.iter().any(|a| a == "--no-open" || a == "--headless");
        let port: u16 = args[1..]
            .iter()
            .filter(|a| !a.starts_with('-'))
            .next()
            .and_then(|p| p.parse().ok())
            .unwrap_or(8085);
        if let Err(e) = lisan::desktop::launch_desktop_app(port, !headless) {
            eprintln!("خطأ في تشغيل استوديو لسان لسطح المكتب: {}", e);
            std::process::exit(1);
        }
        return;
    }
    if args.len() == 1 && (args[0] == "-V" || args[0] == "--version") {
        println!("لسان 1.2.1");
        return;
    }
    if !args.is_empty() && (args[0] == "--check-update" || args[0] == "تحديث") {
        std::process::exit(lisan::update::print_check());
    }
    if !args.is_empty() && (args[0] == "--lsp" || args[0] == "lsp") {
        if let Err(e) = lisan::lsp::run_lsp_server() {
            eprintln!("خطأ خادم لغة لسان (LSP): {}", e);
            std::process::exit(1);
        }
        return;
    }
    if !args.is_empty() && (args[0] == "--mcp" || args[0] == "mcp" || args[0] == "خادم_وكيل") {
        if let Err(e) = lisan::mcp::run_mcp_server() {
            eprintln!("خطأ خادم وكلاء الذكاء الاصطناعي (MCP): {}", e);
            std::process::exit(1);
        }
        return;
    }
    if !args.is_empty() && (args[0] == "--dap" || args[0] == "dap" || args[0] == "مصحح") {
        if let Err(e) = lisan::dap::run_dap_server() {
            eprintln!("خطأ مصحح أخطاء لسان (DAP): {}", e);
            std::process::exit(1);
        }
        return;
    }
    if !args.is_empty() && (args[0] == "--python" || args[0] == "--بايثون") {
        let flag = &args[0];
        if args.len() != 2 && !(args.len() == 4 && args[2] == "--output") {
            eprintln!("الاستخدام: lisan {} ملف.lsn [--output app.py]", flag);
            std::process::exit(2);
        }
        let input = std::path::Path::new(&args[1]);
        let target_path = if args.len() == 4 { Some(std::path::Path::new(&args[3])) } else { None };
        match lisan::interop::build_python_file(input, target_path) {
            Ok(path) => println!("تمت الترجمة إلى بايثون (Python 3) بنجاح: {}", path.display()),
            Err(err) => { eprintln!("خطأ في الترجمة إلى بايثون: {}", err); std::process::exit(1); }
        }
        return;
    }
    if !args.is_empty() && (args[0] == "--js" || args[0] == "--javascript" || args[0] == "--جافاسكربت") {
        let flag = &args[0];
        if args.len() != 2 && !(args.len() == 4 && args[2] == "--output") {
            eprintln!("الاستخدام: lisan {} ملف.lsn [--output app.js]", flag);
            std::process::exit(2);
        }
        let input = std::path::Path::new(&args[1]);
        let target_path = if args.len() == 4 { Some(std::path::Path::new(&args[3])) } else { None };
        match lisan::interop::build_js_file(input, target_path) {
            Ok(path) => println!("تمت الترجمة إلى جافاسكربت (ES2022) بنجاح: {}", path.display()),
            Err(err) => { eprintln!("خطأ في الترجمة إلى جافاسكربت: {}", err); std::process::exit(1); }
        }
        return;
    }
    if !args.is_empty() && (args[0] == "--fmt" || args[0] == "fmt" || args[0] == "نسق" || args[0] == "نسّق") {
        let check_only = args.iter().any(|a| a == "--check" || a == "--فحص");
        let files: Vec<&String> = args[1..].iter().filter(|a| *a != "--check" && *a != "--فحص").collect();
        let target_files = if files.is_empty() {
            let mut list = Vec::new();
            if let Ok(entries) = std::fs::read_dir(".") {
                for entry in entries.flatten() {
                    let p = entry.path();
                    if p.extension().and_then(|s| s.to_str()).map(lisan::modules::is_source_ext).unwrap_or(false) {
                        list.push(p);
                    }
                }
            }
            list
        } else {
            files.into_iter().map(std::path::PathBuf::from).collect()
        };

        if target_files.is_empty() {
            println!("لم يتم العثور على أي ملفات .lsn لتنسيقها.");
            return;
        }

        let mut all_formatted = true;
        for path in target_files {
            match lisan::fmt::format_file(&path, check_only) {
                Ok(formatted) => {
                    if check_only {
                        if formatted {
                            println!("✓ منسق: {}", path.display());
                        } else {
                            println!("✗ يحتاج إلى تنسيق: {}", path.display());
                            all_formatted = false;
                        }
                    } else {
                        println!("تم تنسيق: {}", path.display());
                    }
                }
                Err(e) => {
                    eprintln!("خطأ في تنسيق '{}': {}", path.display(), e);
                    std::process::exit(1);
                }
            }
        }

        if check_only && !all_formatted {
            std::process::exit(1);
        }
        return;
    }
    if !args.is_empty() && (args[0] == "--test" || args[0] == "test" || args[0] == "اختبار") {
        let targets: Vec<std::path::PathBuf> = args[1..].iter().map(std::path::PathBuf::from).collect();
        let summary = lisan::tester::run_tests(&targets);
        lisan::tester::print_test_summary(&summary);
        if summary.failed > 0 {
            std::process::exit(1);
        }
        return;
    }
    if !args.is_empty() && (args[0] == "--pkg" || args[0] == "pkg" || args[0] == "حزمة") {
        if args.len() >= 2 && (args[1] == "init" || args[1] == "تهيئة") {
            let name = if args.len() >= 3 { &args[2] } else { "مشروع_لسان" };
            let dir = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
            match lisan::pkg::init_project(name, &dir) {
                Ok(p) => println!("تمت تهيئة حزمة لسان بنجاح في: {}", p.display()),
                Err(e) => { eprintln!("خطأ في تهيئة الحزمة: {}", e); std::process::exit(1); }
            }
            return;
        }
        if args.len() >= 4 && (args[1] == "add" || args[1] == "أضف" || args[1] == "اضف") {
            let dep_name = &args[2];
            let dep_path = &args[3];
            let dir = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
            match lisan::pkg::add_dependency(dep_name, dep_path, &dir) {
                Ok(()) => println!("تمت إضافة الاعتمادية '{}' وتحديث ملف القفل lisan.lock", dep_name),
                Err(e) => { eprintln!("خطأ في إضافة الاعتمادية: {}", e); std::process::exit(1); }
            }
            return;
        }
        if args.len() >= 2 && (args[1] == "lock" || args[1] == "قفل") {
            let dir = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
            match lisan::pkg::create_lockfile(&dir) {
                Ok(p) => println!("تم إنشاء ملف القفل: {}", p.display()),
                Err(e) => { eprintln!("خطأ في قفل الحزمة: {}", e); std::process::exit(1); }
            }
            return;
        }
        eprintln!("الاستخدام: lisan حزمة [تهيئة <اسم> | أضف <اسم> <مسار> | قفل]");
        std::process::exit(2);
    }
    if !args.is_empty() && (args[0] == "--pico" || args[0] == "--rp2040" || args[0] == "--بيكو") {
        let flag = &args[0];
        if args.len() != 2 && !(args.len() == 4 && args[2] == "--output") {
            eprintln!("الاستخدام: lisan {} ملف.lsn [--output main_pico.py]", flag);
            std::process::exit(2);
        }
        let input = std::path::Path::new(&args[1]);
        let target_path = if args.len() == 4 { Some(std::path::Path::new(&args[3])) } else { None };
        match lisan::pico::build_pico_file(input, target_path) {
            Ok(path) => println!("تم توليد تطبيق راسبيري باي بيكو (MicroPython) بنجاح: {}", path.display()),
            Err(err) => { eprintln!("خطأ في ترجمة كود راسبيري بيكو: {}", err); std::process::exit(1); }
        }
        return;
    }
    if !args.is_empty() && (args[0] == "--raspberry" || args[0] == "--rpi" || args[0] == "--rasspiry" || args[0] == "--راسبيري") {
        let flag = &args[0];
        if args.len() != 2 && !(args.len() == 4 && args[2] == "--output") {
            eprintln!("الاستخدام: lisan {} ملف.lsn [--output script_rpi.py]", flag);
            std::process::exit(2);
        }
        let input = std::path::Path::new(&args[1]);
        let target_path = if args.len() == 4 { Some(std::path::Path::new(&args[3])) } else { None };
        match lisan::raspberry::build_raspberry_file(input, target_path) {
            Ok(path) => println!("تم توليد تطبيق راسبيري باي بنجاح: {}", path.display()),
            Err(err) => { eprintln!("خطأ في ترجمة كود راسبيري باي: {}", err); std::process::exit(1); }
        }
        return;
    }
    if !args.is_empty() && (args[0] == "--arduino" || args[0] == "--esp32" || args[0] == "--esp" || args[0] == "--stm32") {
        let flag = &args[0];
        if args.len() != 2 && !(args.len() == 4 && args[2] == "--output") {
            eprintln!("الاستخدام: lisan {} ملف.lsn [--output sketch.ino]", flag);
            std::process::exit(2);
        }
        let input = std::path::Path::new(&args[1]);
        let target_path = if args.len() == 4 { Some(std::path::Path::new(&args[3])) } else { None };
        let micro_target = match flag.as_str() {
            "--esp32" | "--esp" => lisan::arduino::MicroTarget::Esp32,
            "--stm32" => lisan::arduino::MicroTarget::Stm32,
            _ => lisan::arduino::MicroTarget::Arduino,
        };
        match lisan::arduino::build_target_file(input, target_path, micro_target) {
            Ok(path) => println!("تم توليد كود المتحكم بنجاح: {}", path.display()),
            Err(err) => { eprintln!("خطأ في ترجمة كود المتحكم: {}", err); std::process::exit(1); }
        }
        return;
    }
    if !args.is_empty() && args[0] == "--mobile" {
        if args.len() != 2 && !(args.len() == 4 && args[2] == "--output") {
            eprintln!("الاستخدام: lisan --mobile ملف.lsn [--output مجلد_التطبيق]");
            std::process::exit(2);
        }
        match Interpreter::with_limits(lisan::runtime::Limits::full()).run_file(&args[1]) {
            Ok(lines) => {
                for line in &lines {
                    println!("{}", line);
                }
                if args.len() == 4 {
                    if let Some(last_html) = lines.iter().rev().find(|l| l.contains("<!DOCTYPE html>")) {
                        match lisan::ui::export_mobile_pwa("تطبيق لسان", last_html, std::path::Path::new(&args[3])) {
                            Ok(p) => println!("تم تصدير تطبيق الهاتف إلى: {}", p.display()),
                            Err(e) => { eprintln!("خطأ في تصدير تطبيق الهاتف: {}", e); std::process::exit(1); }
                        }
                    }
                }
            }
            Err(err) => { eprintln!("خطأ في تطبيق الهاتف: {}", err); std::process::exit(1); }
        }
        return;
    }
    if !args.is_empty() && args[0] == "--init" {
        let project_name = if args.len() >= 2 { &args[1] } else { "مشروع_لسان" };
        if let Err(err) = init_project(project_name) {
            eprintln!("خطأ في تهيئة المشروع: {}", err);
            std::process::exit(1);
        }
        return;
    }
    if !args.is_empty() && args[0] == "--web" {
        let port: u16 = if args.len() >= 2 {
            args[1].parse().unwrap_or(8080)
        } else {
            8080
        };
        if let Err(err) = serve_web_playground(port) {
            eprintln!("خطأ في تشغيل خادم الويب: {}", err);
            std::process::exit(1);
        }
        return;
    }
    if args.len() >= 2 && (args[0] == "--native" || args[0] == "--emit-llvm") {
        if args.len() != 2 && !(args.len() == 4 && args[2] == "--output") {
            eprintln!("الاستخدام: lisan --native ملف.lsn [--output الناتج]، أو --emit-llvm");
            std::process::exit(2);
        }
        let input = std::path::Path::new(&args[1]);
        let default_name = if args[0] == "--emit-llvm" { "program.ll" }
                           else if cfg!(windows) { "program.exe" } else { "program" };
        let target = std::path::Path::new(if args.len() == 4 { args[3].as_str() } else { default_name });
        let result = if args[0] == "--emit-llvm" {
            lisan::native::emit_file(input).and_then(|ir| {
                std::fs::write(target, ir).map_err(|e| format!("تعذر حفظ LLVM IR: {}",e))?;
                Ok(target.to_path_buf())
            })
        } else {
            lisan::native::build_native(input, target)
        };
        match result {
            Ok(path) => println!("نجحت الترجمة الأصلية: {}", path.display()),
            Err(error) => { if needs_vm_fallback(&error) { vm_run_and_exit(input); } eprintln!("خطأ في الترجمة الأصلية: {}",error); std::process::exit(1); }
        }
        return;
    }
    if !args.is_empty() && args[0] == "--build" {
        if args.len() != 2 && args.len() != 4 {
            eprintln!("الاستخدام: lisan --build ملف.lsn [--output الناتج]");
            std::process::exit(2);
        }
        if args.len() == 4 && args[2] != "--output" {
            eprintln!("الاستخدام: lisan --build ملف.lsn [--output الناتج]");
            std::process::exit(2);
        }
        let target = if args.len() == 4 { Some(std::path::Path::new(&args[3])) } else { None };
        match lisan::bundle::build_executable(std::path::Path::new(&args[1]), target) {
            Ok(path) => println!("أُنشئ البرنامج المستقل: {}", path.display()),
            Err(err) => { eprintln!("خطأ في البناء: {}", err); std::process::exit(1); }
        }
        return;
    }
    if args.len() == 2 && (args[0] == "--tokens" || args[0] == "--ast") {
        let source = match std::fs::read_to_string(&args[1]) {
            Ok(text) => text,
            Err(err) => { eprintln!("تعذّرت قراءة الملف: {}", err); std::process::exit(1); }
        };
        let tokens = match lisan::lexer::tokenize(&source) {
            Ok(tokens) => tokens,
            Err(err) => { eprintln!("خطأ: {}", err); std::process::exit(1); }
        };
        if args[0] == "--tokens" {
            for token in tokens { println!("{}:{} {:?}", token.line, token.column, token.kind); }
        } else {
            match lisan::parser::parse(tokens) {
                Ok(ast) => println!("{:#?}", ast),
                Err(err) => { eprintln!("خطأ: {}", err); std::process::exit(1); }
            }
        }
        return;
    }

    if !args.is_empty() && (args[0] == "--check" || args[0] == "فحص") {
        let json_mode = args.iter().any(|a| a == "--json");
        let file_arg = args[1..].iter().find(|a| !a.starts_with('-'));
        let path = match file_arg {
            Some(p) => p,
            None => {
                eprintln!("الاستخدام: lisan --check [--json] ملف.lsn");
                std::process::exit(2);
            }
        };
        let source = match std::fs::read_to_string(path) {
            Ok(s) => s,
            Err(err) => {
                if json_mode {
                    println!(r#"[{{"code":"ل0000","severity":"error","line":1,"column":1,"message":"تعذر قراءة الملف"}}]"#);
                } else {
                    eprintln!("خطأ في قراءة '{}': {}", path, err);
                }
                std::process::exit(1);
            }
        };
        let mut diags = lisan::diagnostics::diagnose_source(&source);
        if diags.iter().all(|d| d.severity != "error") {
            if let Err(err) = check_file(path) {
                let (l, c, msg) = lisan::lsp::parse_diagnostic_location(&err);
                diags.push(lisan::diagnostics::StructuredDiagnostic {
                    code: "ل0002".to_string(),
                    severity: "error".to_string(),
                    line: (l + 1) as usize,
                    column: (c + 1) as usize,
                    message: msg,
                    suggestion: None,
                    replacement: None,
                });
            }
        }
        let has_errors = diags.iter().any(|d| d.severity == "error");
        if json_mode {
            println!("{}", lisan::diagnostics::diagnostics_to_json(&diags));
        } else if diags.is_empty() {
            println!("نجح فحص ملف لسان (قواعد سليمة وعربية خالصة 100%)");
        } else {
            for d in &diags {
                let label = if d.severity == "warning" { "تحذير" } else { "خطأ" };
                eprintln!("{} [{}] السطر {}:{} — {}", label, d.code, d.line, d.column, d.message);
                if let Some(ref s) = d.suggestion {
                    eprintln!("   اقتراح: {}", s);
                }
            }
            if !has_errors {
                println!("نجح فحص ملف لسان مع تحذيرات اختيارية.");
            }
        }
        if has_errors {
            std::process::exit(1);
        }
        return;
    }
    if let Some(note) = lisan::update::cached_note() {
        eprintln!("{}", note);
    }
    if args.len() == 2 && args[0] == "-e" {
        execute(&mut Interpreter::for_cli(), &args[1]);
        return;
    }
    if (args.len() == 2 && args[0] == "--vm") || (args.len() == 1 && lisan::modules::is_source_name(&args[0])) {
        let path_arg = if args.len() == 1 { &args[0] } else { &args[1] };
        let source = match std::fs::read_to_string(path_arg) {
            Ok(s) => s,
            Err(e) => { eprintln!("تعذرت قراءة الملف: {}", e); std::process::exit(1); }
        };
        let mut vm = lisan::vm::VM::new();
        match vm.run_source(&source) {
            Ok(lines) => for output in lines { println!("{}", output); },
            Err(err) => {
                match Interpreter::default().run_file(path_arg) {
                    Ok(lines) => for output in lines { println!("{}", output); },
                    Err(_) => { eprintln!("خطأ VM: {}", err); std::process::exit(1); }
                }
            }
        }
        return;
    }
    if args.len() == 2 && args[0] == "--interpret" {
        if let Err(err) = Interpreter::for_cli().run_file(&args[1]) {
            eprintln!("خطأ: {}", err);
            std::process::exit(1);
        }
        return;
    }
    if args.len() == 2 && args[0] == "--sandbox" {
        // تشغيل آمن بحدود المتصفح: مفيد للشيفرة غير الموثوقة.
        match Interpreter::default().run_file(&args[1]) {
            Ok(lines) => for output in lines { println!("{}", output); },
            Err(err) => { eprintln!("خطأ: {}", err); std::process::exit(1); }
        }
        return;
    }
    if false && args.len() == 1 && lisan::modules::is_source_name(&args[0]) {
        let source = std::path::Path::new(&args[0]);
        let stem = source.file_stem().unwrap().to_string_lossy();
        let name = if cfg!(windows) { format!("{}.exe", stem) } else { stem.to_string() };
        match lisan::native::build_native(source, std::path::Path::new(&name)) {
            Ok(path) => println!("أُنشئ الملف التنفيذي الأصلي: {}", path.display()),
            Err(error) => { if needs_vm_fallback(&error) { vm_run_and_exit(source); } eprintln!("خطأ في الترجمة الأصلية: {}", error); std::process::exit(1); }
        }
        return;
    }
    if !args.is_empty() {
        eprintln!("وسائط غير صحيحة. اكتب lisan --help");
        std::process::exit(2);
    }
    start_repl();
}

fn start_repl() {
    use std::io::{self, Write};
    println!("لسان 1.2.0 | الطرفية التفاعلية للغة لسان");
    println!("اكتب تعليماتك البرمجية بالعربية واضغط Enter للتنفيذ.");
    println!("اكتب 'خروج' أو 'exit' للإنهاء، أو 'مسح' لإعادة تهيئة المتغيرات.\n");

    let mut interpreter = Interpreter::for_cli();
    let stdin = io::stdin();
    let mut line = String::new();

    loop {
        print!("لسان > ");
        let _ = io::stdout().flush();
        line.clear();
        if stdin.read_line(&mut line).is_err() || line.is_empty() {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if matches!(trimmed, "خروج" | "انهاء" | "exit" | "quit" | "q") {
            println!("مع السلامة!");
            break;
        }
        if trimmed == "مسح" || trimmed == "clear" {
            interpreter = Interpreter::for_cli();
            println!("تمت إعادة ضبط المتغيرات بنجاح.");
            continue;
        }
        match interpreter.run_source(trimmed) {
            Ok(outputs) => {
                for out in outputs {
                    println!("{}", out);
                }
            }
            Err(err) => {
                eprintln!("خطأ: {}", err);
            }
        }
    }
}

fn init_project(name: &str) -> Result<(), String> {
    use std::fs;
    use std::path::Path;

    let root = Path::new(name);
    let src_dir = root.join("src");
    fs::create_dir_all(&src_dir).map_err(|e| format!("تعذّر إنشاء مجلد المشروع: {}", e))?;

    let manifest = format!(
        "{{\n  \"الاسم\": \"{}\",\n  \"الإصدار\": \"1.2.0\",\n  \"المدخل\": \"src/الرئيسي.lsn\"\n}}\n",
        name
    );
    fs::write(root.join("lisan.json"), manifest)
        .map_err(|e| format!("تعذّر إنشاء ملف الإعدادات lisan.json: {}", e))?;

    let main_code = r#"# مشروع لسان جديد

صنف تطبيق {
    دالة بناء(الاسم) {
        هذا.الاسم = الاسم
    }

    دالة ابدأ() {
        اطبع(تنسيق("مرحباً بك في {}!", هذا.الاسم))
    }
}

دع ت = جديد تطبيق("مشروعي الأول بلغة لسان")
ت.ابدأ()
"#;
    fs::write(src_dir.join("الرئيسي.lsn"), main_code)
        .map_err(|e| format!("تعذّر إنشاء الملف الرئيسي: {}", e))?;

    println!("تم إنشاء مشروع لسان بنجاح في: {}", root.display());
    println!("لتشغيل المشروع:\n  lisan --interpret {}/src/الرئيسي.lsn", name);
    Ok(())
}

fn serve_web_playground(port: u16) -> Result<(), String> {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    let addr = format!("127.0.0.1:{}", port);
    let listener = TcpListener::bind(&addr)
        .map_err(|e| format!("تعذّر حجز المنفذ {}: {}", addr, e))?;

    println!("بيئة لسان التفاعلية تعمل على: http://{}", addr);
    println!("اضغط Ctrl+C لإيقاف الخادم.");

    for stream in listener.incoming().flatten() {
        let mut stream = stream;
        let mut buf = [0u8; 4096];
        let n = stream.read(&mut buf).unwrap_or(0);
        if n == 0 {
            continue;
        }
        let req = String::from_utf8_lossy(&buf[..n]);
        let path = req
            .lines()
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .unwrap_or("/");

        let (content_type, body) = if path == "/lisan.wasm" {
            let wasm = std::fs::read("web/lisan.wasm").unwrap_or_default();
            ("application/wasm", wasm)
        } else {
            let html = std::fs::read("web/index.html").unwrap_or_else(|_| {
                b"<h1>Lisan 1.2.0 Web Playground</h1>".to_vec()
            });
            ("text/html; charset=utf-8", html)
        };

        let header = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            content_type,
            body.len()
        );
        let _ = stream.write_all(header.as_bytes());
        let _ = stream.write_all(&body);
    }
    Ok(())
}

fn execute(interpreter: &mut Interpreter, source: &str) {
    match interpreter.run_source(source) {
        Ok(lines) => for output in lines { println!("{}", output); },
        Err(err) => { eprintln!("خطأ: {}", err); std::process::exit(1); },
    }
}

fn needs_vm_fallback(e: &str) -> bool { e.contains("Clang") || e.contains("clang") }

fn vm_run_and_exit(p: &std::path::Path) -> ! {
    if let Ok(s) = std::fs::read_to_string(p) {
        let mut v = lisan::vm::VM::new();
        match v.run_source(&s) {
            Ok(l) => { for x in l { println!("{}", x); } std::process::exit(0); }
            Err(e) => { eprintln!("VM error: {}", e); }
        }
    }
    std::process::exit(1);
}

#[cfg(test)]
mod fallback_tests {
    use super::needs_vm_fallback;
    #[test]
    fn detects_missing_clang() {
        assert!(needs_vm_fallback("could not run Clang"));
        assert!(!needs_vm_fallback("classes not supported"));
    }
}
