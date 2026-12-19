use crate::ast::{Expr, Function, Op, Stmt};
use std::collections::HashMap;
use std::fmt;

/// حدود التنفيذ. وضع «الصندوق الآمن» يحمي المتصفح والاختبارات من البرامج اللانهائية،
/// أما الوضع الكامل فيشغّل البرامج الحقيقية بلا حد للخطوات كما في بايثون.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Limits {
    /// أقصى عدد لخطوات التنفيذ؛ `None` تعني بلا حد.
    pub max_steps: Option<usize>,
    /// أقصى عمق لاستدعاء الدوال (بايثون: 1000).
    pub max_call_depth: usize,
    /// أقصى عدد لعناصر القائمة أو القاموس.
    pub max_list_size: usize,
}

impl Limits {
    /// حدود آمنة للمتصفح (WebAssembly) والاختبارات وتنفيذ الشيفرة غير الموثوقة.
    pub const fn sandbox() -> Self {
        Self { max_steps: Some(250_000), max_call_depth: 32, max_list_size: 10_000 }
    }

    /// حدود البرامج الحقيقية من سطر الأوامر: بلا حد للخطوات، وعمق استدعاء مثل بايثون.
    /// تتطلب تشغيل المفسّر على خيط بمكدس كبير (انظر `run_with_large_stack`).
    pub const fn full() -> Self {
        Self { max_steps: None, max_call_depth: 1000, max_list_size: 50_000_000 }
    }
}

impl Default for Limits {
    fn default() -> Self { Self::sandbox() }
}

/// حجم المكدس اللازم لتشغيل عمق استدعاء 1000 في المفسّر الشجري.
pub const LARGE_STACK_BYTES: usize = 512 * 1024 * 1024;

/// تشغيل دالة على خيط بمكدس كبير حتى يتسع للاستدعاءات العودية العميقة.
pub fn run_with_large_stack<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::Builder::new()
        .name("lisan-main".into())
        .stack_size(LARGE_STACK_BYTES)
        .spawn(f)
        .expect("تعذّر إنشاء خيط التنفيذ")
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

thread_local! {
    /// حد حجم القوائم للخيط الحالي؛ تستخدمه الدوال المدمجة التي لا تملك وصولًا للمفسّر.
    static LIST_LIMIT: std::cell::Cell<usize> = std::cell::Cell::new(Limits::sandbox().max_list_size);
}

fn max_list_size() -> usize {
    LIST_LIMIT.with(|limit| limit.get())
}

/// Flow through nested statements; loops consume Break/Continue, functions consume Return.
#[derive(Debug, PartialEq)]
enum Flow {
    Next,
    Return(Value),
    Break,
    Continue,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Number(f64),
    Text(String),
    Bool(bool),
    Null,
    List(std::rc::Rc<std::cell::RefCell<Vec<Value>>>),
    Map(std::rc::Rc<std::cell::RefCell<Vec<(String, Value)>>>),
    Tuple(Vec<Value>),
    Set(std::rc::Rc<std::cell::RefCell<Vec<Value>>>),
    Instance {
        class_name: String,
        fields: std::rc::Rc<std::cell::RefCell<Vec<(String, Value)>>>,
    },
    Module {
        name: String,
        exports: std::rc::Rc<std::cell::RefCell<Vec<(String, Value)>>>,
    },
    Lambda {
        params: Vec<String>,
        body: Vec<Stmt>,
        captured: Vec<(String, Value)>,
    },
}

impl Value {
    pub fn list(items: Vec<Value>) -> Self {
        Value::List(std::rc::Rc::new(std::cell::RefCell::new(items)))
    }

    pub fn map(pairs: Vec<(String, Value)>) -> Self {
        Value::Map(std::rc::Rc::new(std::cell::RefCell::new(pairs)))
    }

    pub fn set(items: Vec<Value>) -> Self {
        let mut unique = Vec::new();
        for item in items {
            if !unique.contains(&item) {
                unique.push(item);
            }
        }
        Value::Set(std::rc::Rc::new(std::cell::RefCell::new(unique)))
    }

    pub fn is_truthy(&self) -> bool {
        match self {
            Value::Bool(b) => *b,
            Value::Number(n) => *n != 0.0 && !n.is_nan(),
            Value::Text(s) => !s.is_empty(),
            Value::Null => false,
            Value::List(l) => !l.borrow().is_empty(),
            Value::Tuple(t) => !t.is_empty(),
            Value::Set(s) => !s.borrow().is_empty(),
            Value::Map(m) => !m.borrow().is_empty(),
            Value::Instance { .. } | Value::Module { .. } | Value::Lambda { .. } => true,
        }
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Number(n) => write!(f, "{}", n),
            Value::Text(s) => write!(f, "{}", s),
            Value::Bool(true) => write!(f, "صحيح"),
            Value::Bool(false) => write!(f, "خطأ"),
            Value::Null => write!(f, "لاشيء"),
            Value::Module { name, .. } => write!(f, "<وحدة '{}'>", name),
            Value::Lambda { params, .. } => write!(f, "<دالة({})>", params.join("، ")),
            Value::Instance { class_name, fields } => {
                write!(f, "{} {{", class_name)?;
                let borrowed = fields.borrow();
                for (i, (key, value)) in borrowed.iter().enumerate() {
                    if i > 0 { write!(f, "، ")?; }
                    write!(f, "{}: {}", key, value)?;
                }
                write!(f, "}}")
            }
            Value::Tuple(items) => {
                write!(f, "(")?;
                for (i, item) in items.iter().enumerate() {
                    if i > 0 { write!(f, "، ")?; }
                    match item {
                        Value::Text(s) => write!(f, "{:?}", s)?,
                        value => write!(f, "{}", value)?,
                    }
                }
                write!(f, ")")
            }
            Value::Set(items) => {
                write!(f, "مجموعة([")?;
                let borrowed = items.borrow();
                for (i, item) in borrowed.iter().enumerate() {
                    if i > 0 { write!(f, "، ")?; }
                    match item {
                        Value::Text(s) => write!(f, "{:?}", s)?,
                        value => write!(f, "{}", value)?,
                    }
                }
                write!(f, "])")
            }
            Value::Map(pairs) => {
                write!(f, "{{")?;
                let borrowed = pairs.borrow();
                for (i, (key, value)) in borrowed.iter().enumerate() {
                    if i > 0 { write!(f, "، ")?; }
                    write!(f, "{:?}: ", key)?;
                    match value {
                        Value::Text(text) => write!(f, "{:?}", text)?,
                        other => write!(f, "{}", other)?,
                    }
                }
                write!(f, "}}")
            }
            Value::List(items) => {
                write!(f, "[")?;
                let borrowed = items.borrow();
                for (i, item) in borrowed.iter().enumerate() {
                    if i > 0 { write!(f, "، ")?; }
                    match item {
                        Value::Text(s) => write!(f, "{:?}", s)?,
                        value => write!(f, "{}", value)?,
                    }
                }
                write!(f, "]")
            }
        }
    }
}

pub struct Interpreter {
    pub scopes: Vec<HashMap<String, Value>>,
    pub functions: HashMap<String, Function>,
    pub classes: HashMap<String, crate::ast::ClassDef>,
    output: Vec<String>,
    steps: usize,
    call_depth: usize,
    limits: Limits,
    /// عند التفعيل تُطبع المخرجات فورًا على الشاشة بدل تجميعها حتى نهاية البرنامج.
    stream_output: bool,
    pub current_span: Option<(usize, usize)>,
    pub call_stack: Vec<(String, Option<(usize, usize)>)>,
}

impl Default for Interpreter {
    fn default() -> Self {
        Self::with_limits(Limits::sandbox())
    }
}

impl Interpreter {
    /// مفسّر بحدود تنفيذ محددة.
    pub fn with_limits(limits: Limits) -> Self {
        Self {
            scopes: vec![HashMap::new()],
            functions: HashMap::new(),
            classes: HashMap::new(),
            output: Vec::new(),
            steps: 0,
            call_depth: 0,
            limits,
            stream_output: false,
            current_span: None,
            call_stack: Vec::new(),
        }
    }

    /// مفسّر للبرامج الحقيقية من سطر الأوامر: بلا حد للخطوات، وطباعة فورية للمخرجات.
    /// يجب تشغيله داخل `run_with_large_stack`.
    pub fn for_cli() -> Self {
        let mut interpreter = Self::with_limits(Limits::full());
        interpreter.stream_output = true;
        interpreter
    }

    pub fn limits(&self) -> Limits {
        self.limits
    }

    fn emit(&mut self, line: String) {
        if self.stream_output {
            use std::io::Write;
            let stdout = std::io::stdout();
            let mut handle = stdout.lock();
            let _ = writeln!(handle, "{}", line);
            let _ = handle.flush();
        } else {
            self.output.push(line);
        }
    }

    pub fn run_source(&mut self, source: &str) -> Result<Vec<String>, String> {
        let tokens = crate::lexer::tokenize(source)?;
        let statements = crate::parser::parse(tokens)?;
        self.run_program(&statements)
    }

    /// Run a UTF-8 .lsn file and its imports relative to each source file.
    pub fn run_file(&mut self, path: impl AsRef<std::path::Path>) -> Result<Vec<String>, String> {
        let statements = crate::modules::load_file(path.as_ref())?;
        self.run_program(&statements)
    }

    /// Execute an already parsed, import-resolved program. Used by the bundler.
    pub fn run_program(&mut self, statements: &[Stmt]) -> Result<Vec<String>, String> {
        self.output.clear();
        self.steps = 0;
        self.current_span = None;
        self.call_stack.clear();
        let list_limit = self.limits.max_list_size;
        let previous_limit = LIST_LIMIT.with(|limit| limit.replace(list_limit));
        let result = self.execute_statements(&statements, false);
        LIST_LIMIT.with(|limit| limit.set(previous_limit));
        match result {
            Ok(Flow::Next) => {},
            Ok(Flow::Return(_)) => {
                let err = self.format_runtime_error("لا يجوز استخدام أرجع خارج الدالة");
                self.current_span = None;
                self.call_stack.clear();
                return Err(err);
            }
            Ok(Flow::Break) | Ok(Flow::Continue) => {
                let err = self.format_runtime_error("لا يجوز استخدام تحكم حلقة خارج الحلقة");
                self.current_span = None;
                self.call_stack.clear();
                return Err(err);
            }
            Err(err) => {
                let formatted = self.format_runtime_error(&err);
                self.current_span = None;
                self.call_stack.clear();
                return Err(formatted);
            }
        }
        Ok(std::mem::take(&mut self.output))
    }

    /// صياغة خطأ التشغيل مع تتبع مسار الاستدعاء وأرقام السطور (Traceback).
    pub fn format_runtime_error(&self, message: &str) -> String {
        if message.starts_with("تتبع مسار التنفيذ") || message.starts_with("خطأ تشغيل") {
            return message.to_string();
        }
        let mut out = String::new();
        if !self.call_stack.is_empty() {
            out.push_str("تتبع مسار التنفيذ (آخر استدعاء هو الأحدث):\n");
            for (fn_name, span) in &self.call_stack {
                match span {
                    Some((l, c)) => out.push_str(&format!("  السطر {}، العمود {}: في «{}»\n", l, c, fn_name)),
                    None => out.push_str(&format!("  في «{}»\n", fn_name)),
                }
            }
        }
        let location = match self.current_span {
            Some((l, c)) => format!("السطر {}، العمود {}: ", l, c),
            None => String::new(),
        };
        out.push_str(&format!("خطأ تشغيل: {}{}", location, message));
        out
    }

    fn tick(&mut self) -> Result<(), String> {
        self.steps += 1;
        match self.limits.max_steps {
            Some(max) if self.steps > max => {
                Err("تجاوز البرنامج الحد الآمن لعدد خطوات التنفيذ".into())
            }
            _ => Ok(()),
        }
    }

    fn execute_statements(&mut self, stmts: &[Stmt], scoped: bool) -> Result<Flow, String> {
        if scoped { self.scopes.push(HashMap::new()); }
        let result = (|| {
            for stmt in stmts {
                match self.execute(stmt)? {
                    Flow::Next => {},
                    signal => return Ok(signal),
                }
            }
            Ok(Flow::Next)
        })();
        if scoped { self.scopes.pop(); }
        result
    }

    fn execute(&mut self, mut stmt: &Stmt) -> Result<Flow, String> {
        self.tick()?;
        let mut prev_span = None;
        while let Stmt::Spanned(inner, line, col) = stmt {
            if prev_span.is_none() {
                prev_span = Some(self.current_span);
            }
            self.current_span = Some((*line, *col));
            stmt = inner;
        }
        let res = self.execute_unspanned(stmt);
        if res.is_ok() {
            if let Some(prev) = prev_span {
                self.current_span = prev;
            }
        }
        res
    }

    fn execute_unspanned(&mut self, stmt: &Stmt) -> Result<Flow, String> {
        match stmt {
            Stmt::Import(name) => {
                if let Some(builtin_src) = crate::modules::resolve_builtin_module(name) {
                    let tokens = crate::lexer::tokenize(builtin_src)?;
                    let stmts = crate::parser::parse(tokens)?;
                    for s in &stmts {
                        match s.unwrap_spanned() {
                            Stmt::Let(var_name, expr) => {
                                let val = self.eval(expr)?;
                                self.scopes[0].insert(var_name.clone(), val);
                            }
                            Stmt::Function(func) => {
                                self.functions.insert(func.name.clone(), func.clone());
                            }
                            Stmt::Class(cls) => {
                                self.classes.insert(cls.name.clone(), cls.clone());
                            }
                            _ => {
                                self.execute(s)?;
                            }
                        }
                    }
                    return Ok(Flow::Next);
                }
                return Err("استورد تعمل فقط عند تشغيل ملف .lsn وليس من النص التفاعلي".into());
            }
            Stmt::ImportModule { module, alias } => {
                let target_name = alias.clone().unwrap_or_else(|| {
                    if crate::modules::is_source_name(module) {
                        std::path::Path::new(module)
                            .file_stem()
                            .and_then(|s| s.to_str())
                            .unwrap_or(module)
                            .to_string()
                    } else {
                        module.clone()
                    }
                });
                let norm = crate::diagnostics::normalize_arabic(module);
                let is_math = matches!(norm.as_str(), "رياضيات" | "math");
                let is_stats = matches!(norm.as_str(), "إحصاء" | "احصاء" | "stats" | "statistics");
                let is_sys = matches!(norm.as_str(), "نظام" | "sys" | "os");
                let is_fs = matches!(norm.as_str(), "ملفات" | "io" | "fs");
                let is_time = matches!(norm.as_str(), "وقت" | "time");
                let is_rand = matches!(norm.as_str(), "عشوائي" | "random");
                let is_json = matches!(norm.as_str(), "جيسون" | "json");
                let is_net = matches!(norm.as_str(), "شبكة" | "شبكه" | "شبكات" | "net" | "network" | "http");
                let is_text = matches!(norm.as_str(), "نصوص" | "نص" | "text" | "string" | "strings");
                let is_date = matches!(norm.as_str(), "تاريخ" | "date" | "datetime");
                let is_csv = matches!(norm.as_str(), "csv" | "سي_إس_في" | "سي_اس_في");

                if is_math || is_stats || is_sys || is_fs || is_time || is_rand || is_json || is_net || is_text || is_date || is_csv {
                    let mut initial_exports = Vec::new();
                    if is_math {
                        initial_exports.push(("ط".to_string(), Value::Number(std::f64::consts::PI)));
                        initial_exports.push(("قيمة_ط".to_string(), Value::Number(std::f64::consts::PI)));
                        initial_exports.push(("هـ".to_string(), Value::Number(std::f64::consts::E)));
                        initial_exports.push(("قيمة_هـ".to_string(), Value::Number(std::f64::consts::E)));
                    }
                    let mod_val = Value::Module {
                        name: module.clone(),
                        exports: std::rc::Rc::new(std::cell::RefCell::new(initial_exports)),
                    };
                    self.scopes.last_mut().expect("scope exists").insert(target_name, mod_val);
                    return Ok(Flow::Next);
                }

                if let Some(builtin_src) = crate::modules::resolve_builtin_module(module) {
                    let tokens = crate::lexer::tokenize(builtin_src)?;
                    let stmts = crate::parser::parse(tokens)?;
                    let mut child = Interpreter::for_cli();
                    child.run_program(&stmts)?;
                    let mut exports = Vec::new();
                    for (k, v) in &child.scopes[0] {
                        exports.push((k.clone(), v.clone()));
                    }
                    for (fname, func) in &child.functions {
                        exports.push((fname.clone(), Value::Lambda {
                            params: func.params.clone(),
                            body: func.body.clone(),
                            captured: Vec::new(),
                        }));
                    }
                    let mod_val = Value::Module {
                        name: module.clone(),
                        exports: std::rc::Rc::new(std::cell::RefCell::new(exports)),
                    };
                    self.scopes.last_mut().expect("scope exists").insert(target_name, mod_val);
                    return Ok(Flow::Next);
                }

                let p = std::path::Path::new(module);
                if p.exists() || crate::modules::is_source_name(module) {
                    let stmts = crate::modules::load_file(p)?;
                    let mut child = Interpreter::for_cli();
                    child.run_program(&stmts)?;
                    let mut exports = Vec::new();
                    for (k, v) in &child.scopes[0] {
                        exports.push((k.clone(), v.clone()));
                    }
                    for (fname, func) in &child.functions {
                        exports.push((fname.clone(), Value::Lambda {
                            params: func.params.clone(),
                            body: func.body.clone(),
                            captured: Vec::new(),
                        }));
                    }
                    let mod_val = Value::Module {
                        name: module.clone(),
                        exports: std::rc::Rc::new(std::cell::RefCell::new(exports)),
                    };
                    self.scopes.last_mut().expect("scope exists").insert(target_name, mod_val);
                    return Ok(Flow::Next);
                }

                return Err(format!("الوحدة '{}' غير معروفة ولا يمكن العثور عليها", module));
            }
            Stmt::FromImport { module, items } => {
                let norm = crate::diagnostics::normalize_arabic(module);
                let is_math = matches!(norm.as_str(), "رياضيات" | "math");
                let is_stats = matches!(norm.as_str(), "إحصاء" | "احصاء" | "stats" | "statistics");
                let is_sys = matches!(norm.as_str(), "نظام" | "sys" | "os");
                let is_fs = matches!(norm.as_str(), "ملفات" | "io" | "fs");
                let is_time = matches!(norm.as_str(), "وقت" | "time");
                let is_rand = matches!(norm.as_str(), "عشوائي" | "random");
                let is_json = matches!(norm.as_str(), "جيسون" | "json");
                let is_net = matches!(norm.as_str(), "شبكة" | "شبكه" | "شبكات" | "net" | "network" | "http");
                let is_text = matches!(norm.as_str(), "نصوص" | "نص" | "text" | "string" | "strings");
                let is_date = matches!(norm.as_str(), "تاريخ" | "date" | "datetime");
                let is_csv = matches!(norm.as_str(), "csv" | "سي_إس_في" | "سي_اس_في");

                if is_math || is_stats || is_sys || is_fs || is_time || is_rand || is_json || is_net || is_text || is_date || is_csv {
                    for item in items {
                        if (item == "ط" || item == "قيمة_ط") && is_math {
                            self.scopes.last_mut().expect("scope exists").insert(item.clone(), Value::Number(std::f64::consts::PI));
                        } else if (item == "هـ" || item == "قيمة_هـ") && is_math {
                            self.scopes.last_mut().expect("scope exists").insert(item.clone(), Value::Number(std::f64::consts::E));
                        } else if is_builtin(item) {
                            // Function is built-in; already available via call_builtin
                        } else {
                            return Err(format!("العنصر '{}' غير موجود في الوحدة القياسية '{}'", item, module));
                        }
                    }
                    return Ok(Flow::Next);
                }

                let stmts = if let Some(builtin_src) = crate::modules::resolve_builtin_module(module) {
                    let tokens = crate::lexer::tokenize(builtin_src)?;
                    crate::parser::parse(tokens)?
                } else {
                    let p = std::path::Path::new(module);
                    crate::modules::load_file(p)?
                };
                let mut child = Interpreter::for_cli();
                child.run_program(&stmts)?;
                for item in items {
                    let mut found = false;
                    if let Some(val) = child.scopes[0].get(item) {
                        self.scopes.last_mut().expect("scope exists").insert(item.clone(), val.clone());
                        found = true;
                    }
                    if let Some(func) = child.functions.get(item) {
                        self.functions.insert(item.clone(), func.clone());
                        found = true;
                    }
                    if let Some(cls) = child.classes.get(item) {
                        self.classes.insert(item.clone(), cls.clone());
                        found = true;
                    }
                    if !found {
                        return Err(format!("العنصر '{}' غير موجود في الوحدة '{}'", item, module));
                    }
                }
                return Ok(Flow::Next);
            }
            Stmt::Let(name, expr) => {
                let value = self.eval(expr)?;
                let scope = self.scopes.last_mut().expect("scope exists");
                if scope.contains_key(name) {
                    return Err(format!("المتغير '{}' معرّف من قبل في هذا النطاق", name));
                }
                scope.insert(name.clone(), value);
            }
            Stmt::LetUnpack(names, expr) => {
                let value = self.eval(expr)?;
                let items: Vec<Value> = match value {
                    Value::List(l) => l.borrow().clone(),
                    Value::Tuple(t) => t,
                    _ => return Err("فك التعبئة يتطلب قائمة أو صفًا".into()),
                };
                if items.len() != names.len() {
                    return Err(format!("فشل فك التعبئة: عدد المتغيرات ({}) لا يطابق عدد العناصر ({})", names.len(), items.len()));
                }
                let scope = self.scopes.last_mut().expect("scope exists");
                for (name, item) in names.iter().zip(items) {
                    if scope.contains_key(name) {
                        return Err(format!("المتغير '{}' معرّف من قبل في هذا النطاق", name));
                    }
                    scope.insert(name.clone(), item);
                }
            }
            Stmt::Print(expr) => {
                let value = self.eval(expr)?;
                self.emit(value.to_string());
            }
            Stmt::Expr(expr) => { self.eval(expr)?; }
            Stmt::Block(stmts) => { return self.execute_statements(stmts, true); }
            Stmt::If(cond, yes, no) => {
                if self.eval_bool(cond)? { return self.execute_statements(yes, true); }
                if let Some(no) = no { return self.execute_statements(no, true); }
            }
            Stmt::While(cond, stmts) => {
                loop {
                    self.tick()?;
                    if !self.eval_bool(cond)? { break; }
                    match self.execute_statements(stmts, true)? {
                        Flow::Next | Flow::Continue => {},
                        Flow::Break => break,
                        signal @ Flow::Return(_) => return Ok(signal),
                    }
                }
            }
            Stmt::ForEach(name, iterable, stmts) => {
                let values = match self.eval(iterable)? {
                    Value::List(items) => items.borrow().clone(),
                    Value::Tuple(items) => items,
                    Value::Set(items) => items.borrow().clone(),
                    Value::Text(s) => s.chars().map(|c| Value::Text(c.to_string())).collect(),
                    _ => return Err("حلقة لكل تتطلب قائمة أو صفًا أو مجموعة أو نصًا".into()),
                };
                for value in values {
                    self.tick()?;
                    self.scopes.push(HashMap::from([(name.clone(), value)]));
                    let result = self.execute_statements(stmts, false);
                    self.scopes.pop();
                    match result? {
                        Flow::Next | Flow::Continue => {},
                        Flow::Break => break,
                        signal @ Flow::Return(_) => return Ok(signal),
                    }
                }
            }
            Stmt::ForEachUnpack(names, iterable, stmts) => {
                let values = match self.eval(iterable)? {
                    Value::List(items) => items.borrow().clone(),
                    Value::Tuple(items) => items,
                    Value::Set(items) => items.borrow().clone(),
                    _ => return Err("حلقة لكل مع فك التعبئة تتطلب قائمة أو صفًا أو مجموعة من العناصر".into()),
                };
                for element in values {
                    self.tick()?;
                    let sub_items: Vec<Value> = match element {
                        Value::List(items) => items.borrow().clone(),
                        Value::Tuple(items) => items,
                        _ => return Err("كل عنصر في حلقة فك التعبئة يجب أن يكون قائمة أو صفًا".into()),
                    };
                    if sub_items.len() != names.len() {
                        return Err(format!("فشل فك التعبئة في حلقة لكل: عدد المتغيرات ({}) لا يطابق عدد العناصر ({})", names.len(), sub_items.len()));
                    }
                    let mut scope = HashMap::new();
                    for (name, val) in names.iter().zip(sub_items) {
                        scope.insert(name.clone(), val);
                    }
                    self.scopes.push(scope);
                    let result = self.execute_statements(stmts, false);
                    self.scopes.pop();
                    match result? {
                        Flow::Next | Flow::Continue => {},
                        Flow::Break => break,
                        signal @ Flow::Return(_) => return Ok(signal),
                    }
                }
            }
            Stmt::With { expr, alias, body } => {
                let target_obj = self.eval(expr)?;
                let enter_val = match &target_obj {
                    Value::Instance { class_name, .. } => {
                        if let Ok(Some((owner_class, enter_method))) = self.find_class_method(class_name, "ادخل") {
                            let span = self.current_span;
                            self.call_stack.push((format!("{}.ادخل", owner_class), span));
                            let res = self.invoke_method(target_obj.clone(), &owner_class, &enter_method, vec![]);
                            if res.is_ok() { self.call_stack.pop(); }
                            res?
                        } else {
                            target_obj.clone()
                        }
                    }
                    _ => target_obj.clone(),
                };

                let mut scope = HashMap::new();
                if let Some(alias_name) = alias {
                    scope.insert(alias_name.clone(), enter_val);
                }
                self.scopes.push(scope);
                let body_result = self.execute_statements(body, false);
                self.scopes.pop();

                if let Value::Instance { class_name, .. } = &target_obj {
                    if let Ok(Some((owner_class, exit_method))) = self.find_class_method(class_name, "اخرج") {
                        let span = self.current_span;
                        self.call_stack.push((format!("{}.اخرج", owner_class), span));
                        let exit_res = self.invoke_method(target_obj.clone(), &owner_class, &exit_method, vec![]);
                        if exit_res.is_ok() { self.call_stack.pop(); }
                        let _ = exit_res;
                    }
                }

                return body_result;
            }
            Stmt::Function(f) => {
                if self.call_depth > 0 {
                    let mut captured = Vec::new();
                    for scope in self.scopes.iter().skip(1) {
                        for (k, v) in scope {
                            if let Some((_, existing)) = captured.iter_mut().find(|(ek, _): &&mut (String, Value)| ek == k) {
                                *existing = v.clone();
                            } else {
                                captured.push((k.clone(), v.clone()));
                            }
                        }
                    }
                    let lambda = Value::Lambda {
                        params: f.params.clone(),
                        body: f.body.clone(),
                        captured,
                    };
                    if let Some(current_scope) = self.scopes.last_mut() {
                        current_scope.insert(f.name.clone(), lambda);
                    }
                } else {
                    self.functions.insert(f.name.clone(), f.clone());
                }
            }
            Stmt::Class(c) => {
                if c.parent.as_deref() == Some(c.name.as_str()) {
                    return Err(format!("لا يجوز للصنف '{}' أن يرث من نفسه", c.name));
                }
                self.classes.insert(c.name.clone(), c.clone());
            }
            Stmt::Return(expr) => {
                let value = match expr { Some(expr) => self.eval(expr)?, None => Value::Null };
                return Ok(Flow::Return(value));
            }
            Stmt::Break => return Ok(Flow::Break),
            Stmt::Continue => return Ok(Flow::Continue),
            Stmt::Throw(expr) => {
                let value = self.eval(expr)?;
                return Err(value.to_string());
            }
            Stmt::TryCatch { try_body, catch_var, catch_body, finally_body } => {
                let stack_len = self.call_stack.len();
                let prev_span = self.current_span;
                let try_res = self.execute_statements(try_body, true);
                let mut outcome = match try_res {
                    Ok(signal) => Ok(signal),
                    Err(err_msg) => {
                        self.call_stack.truncate(stack_len);
                        self.current_span = prev_span;
                        self.scopes.push(HashMap::new());
                        if let Some(var) = catch_var {
                            self.scopes.last_mut().unwrap().insert(var.clone(), Value::Text(err_msg));
                        }
                        let catch_res = self.execute_statements(catch_body, false);
                        self.scopes.pop();
                        catch_res
                    }
                };
                if let Some(finally) = finally_body {
                    let saved_err_state = if outcome.is_err() {
                        let state = (self.call_stack.clone(), self.current_span);
                        self.call_stack.truncate(stack_len);
                        self.current_span = prev_span;
                        Some(state)
                    } else {
                        None
                    };
                    let fin_res = self.execute_statements(finally, true)?;
                    if matches!(fin_res, Flow::Return(_) | Flow::Break | Flow::Continue) {
                        outcome = Ok(fin_res);
                    } else if let Some((saved_stack, saved_span)) = saved_err_state {
                        self.call_stack = saved_stack;
                        self.current_span = saved_span;
                    }
                }
                return outcome;
            }
            Stmt::Match { target, cases, default_case } => {
                let target_val = self.eval(target)?;
                let mut matched = false;
                for (case_expr, case_stmts) in cases {
                    let case_val = self.eval(case_expr)?;
                    if target_val == case_val {
                        matched = true;
                        let flow = self.execute_statements(case_stmts, true)?;
                        if flow != Flow::Next { return Ok(flow); }
                        break;
                    }
                }
                if !matched {
                    if let Some(def_stmts) = default_case {
                        let flow = self.execute_statements(def_stmts, true)?;
                        if flow != Flow::Next { return Ok(flow); }
                    }
                }
            }
            Stmt::Spanned(_, _, _) => unreachable!(),
        }
        Ok(Flow::Next)
    }

    fn get_variable(&self, name: &str) -> Result<Value, String> {
        if let Some(val) = self.scopes.iter().rev().find_map(|scope| scope.get(name)) {
            return Ok(val.clone());
        }
        if name == "ط" || name == "قيمة_ط" {
            return Ok(Value::Number(std::f64::consts::PI));
        }
        if name == "هـ" || name == "قيمة_هـ" {
            return Ok(Value::Number(std::f64::consts::E));
        }
        if let Some(f) = self.functions.get(name) {
            return Ok(Value::Lambda {
                params: f.params.clone(),
                body: f.body.clone(),
                captured: Vec::new(),
            });
        }
        let mut available: Vec<&str> = Vec::new();
        for scope in &self.scopes {
            for k in scope.keys() {
                available.push(k.as_str());
            }
        }
        for f in self.functions.keys() {
            available.push(f.as_str());
        }
        for c in self.classes.keys() {
            available.push(c.as_str());
        }
        Err(crate::diagnostics::suggest_variable_error(name, &available))
    }

    fn assign_variable(&mut self, name: &str, value: Value) -> Result<Value, String> {
        for scope in self.scopes.iter_mut().rev() {
            if scope.contains_key(name) {
                scope.insert(name.to_string(), value.clone());
                return Ok(value);
            }
        }
        Err(format!("لا يمكن الإسناد لمتغير غير معرّف: '{}'", name))
    }

    fn eval_bool(&mut self, expr: &Expr) -> Result<bool, String> {
        match self.eval(expr)? {
            Value::Bool(b) => Ok(b),
            _ => Err("الشرط يجب أن ينتج قيمة منطقية (صحيح أو خطأ)".into()),
        }
    }

    fn eval(&mut self, mut expr: &Expr) -> Result<Value, String> {
        self.tick()?;
        let mut prev_span = None;
        while let Expr::Spanned(inner, line, col) = expr {
            if prev_span.is_none() {
                prev_span = Some(self.current_span);
            }
            self.current_span = Some((*line, *col));
            expr = inner;
        }
        let res = self.eval_unspanned(expr);
        if res.is_ok() {
            if let Some(prev) = prev_span {
                self.current_span = prev;
            }
        }
        res
    }

    fn eval_unspanned(&mut self, expr: &Expr) -> Result<Value, String> {
        match expr {
            Expr::Number(n) => Ok(Value::Number(*n)),
            Expr::Text(s) => Ok(Value::Text(s.clone())),
            Expr::Bool(b) => Ok(Value::Bool(*b)),
            Expr::Null => Ok(Value::Null),
            Expr::List(items) => {
                if items.len() > max_list_size() { return Err("القائمة تجاوزت الحد الأقصى".into()); }
                let mut values = Vec::with_capacity(items.len());
                for item in items { values.push(self.eval(item)?); }
                Ok(Value::list(values))
            }
            Expr::Map(pairs) => {
                if pairs.len() > max_list_size() { return Err("القاموس تجاوز الحد الأقصى".into()); }
                let mut result: Vec<(String, Value)> = Vec::new();
                for (key, item) in pairs {
                    if result.iter().any(|(existing, _)| existing == key) {
                        return Err(format!("مفتاح مكرر في القاموس: '{}'", key));
                    }
                    let value = self.eval(item)?;
                    result.push((key.clone(), value));
                }
                Ok(Value::map(result))
            }
            Expr::Variable(name) => self.get_variable(name),
            Expr::Assign(name, expr) => {
                let value = self.eval(expr)?;
                self.assign_variable(name, value)
            }
            Expr::AssignUnpack(names, expr) => {
                let val = self.eval(expr)?;
                let items: Vec<Value> = match &val {
                    Value::List(l) => l.borrow().clone(),
                    Value::Tuple(t) => t.clone(),
                    _ => return Err("فك التعبئة يتطلب قائمة أو صفًا".into()),
                };
                if items.len() != names.len() {
                    return Err(format!("فشل فك التعبئة: عدد المتغيرات ({}) لا يطابق عدد العناصر ({})", names.len(), items.len()));
                }
                for (name, item) in names.iter().zip(items) {
                    self.assign_variable(name, item)?;
                }
                Ok(val)
            }
            Expr::FString(parts) => {
                let mut out = String::new();
                for part in parts {
                    let val = self.eval(part)?;
                    match val {
                        Value::Text(s) => out.push_str(&s),
                        other => out.push_str(&other.to_string()),
                    }
                }
                Ok(Value::Text(out))
            }
            Expr::Index(target, index) => {
                let value = self.eval(target)?;
                let key = self.eval(index)?;
                match value {
                    Value::List(items) => {
                        let idx = checked_index(key)?;
                        let borrowed = items.borrow();
                        borrowed.get(idx).cloned().ok_or_else(|| format!("الفهرس {} خارج حدود القائمة", idx))
                    }
                    Value::Tuple(items) => {
                        let idx = checked_index(key)?;
                        items.get(idx).cloned().ok_or_else(|| format!("الفهرس {} خارج حدود الصف", idx))
                    }
                    Value::Text(text) => {
                        let idx = checked_index(key)?;
                        text.chars().nth(idx).map(|c| Value::Text(c.to_string()))
                            .ok_or_else(|| format!("الفهرس {} خارج حدود النص", idx))
                    }
                    Value::Map(items) => {
                        let key = checked_key(key)?;
                        let borrowed = items.borrow();
                        if let Some((_, value)) = borrowed.iter().find(|(stored, _)| stored == &key) {
                            Ok(value.clone())
                        } else {
                            let available_keys: Vec<&str> = borrowed.iter().map(|(k, _)| k.as_str()).collect();
                            Err(crate::diagnostics::suggest_dict_key_error(&key, &available_keys))
                        }
                    }
                    Value::Instance { class_name: _, ref fields } => {
                        let key = checked_key(key)?;
                        let borrowed = fields.borrow();
                        if let Some((_, value)) = borrowed.iter().find(|(k, _)| k == &key) {
                            Ok(value.clone())
                        } else {
                            let available_keys: Vec<&str> = borrowed.iter().map(|(k, _)| k.as_str()).collect();
                            Err(crate::diagnostics::suggest_dict_key_error(&key, &available_keys))
                        }
                    }
                    _ => Err("الفهرسة تتطلب قائمة أو صفًا أو نصًا أو قاموسًا أو كائنًا".into()),
                }
            }
            Expr::Slice(target, start, end, step) => {
                let target_val = self.eval(target)?;
                let start_idx = match start {
                    Some(s) => Some(checked_int(&self.eval(s)?, "تقطيع")?),
                    None => None,
                };
                let end_idx = match end {
                    Some(e) => Some(checked_int(&self.eval(e)?, "تقطيع")?),
                    None => None,
                };
                let step_val = match step {
                    Some(st) => Some(checked_int(&self.eval(st)?, "تقطيع")?),
                    None => None,
                };
                match target_val {
                    Value::List(items) => {
                        let borrowed = items.borrow();
                        let indices = compute_slice_indices(borrowed.len(), start_idx, end_idx, step_val)?;
                        let sliced: Vec<Value> = indices.iter().map(|&i| borrowed[i].clone()).collect();
                        Ok(Value::list(sliced))
                    }
                    Value::Tuple(items) => {
                        let indices = compute_slice_indices(items.len(), start_idx, end_idx, step_val)?;
                        let sliced: Vec<Value> = indices.iter().map(|&i| items[i].clone()).collect();
                        Ok(Value::Tuple(sliced))
                    }
                    Value::Text(text) => {
                        let chars: Vec<char> = text.chars().collect();
                        let indices = compute_slice_indices(chars.len(), start_idx, end_idx, step_val)?;
                        let sliced: String = indices.iter().map(|&i| chars[i]).collect();
                        Ok(Value::Text(sliced))
                    }
                    _ => Err("التقطيع مدعوم فقط للقوائم والصفوف والنصوص".into()),
                }
            }
            Expr::ListComprehension { expr, var, iterable, condition } => {
                let iter_val = self.eval(iterable)?;
                let items: Vec<Value> = match iter_val {
                    Value::List(l) => l.borrow().clone(),
                    Value::Tuple(t) => t,
                    Value::Set(s) => s.borrow().clone(),
                    Value::Text(t) => t.chars().map(|c| Value::Text(c.to_string())).collect(),
                    _ => return Err("التوليد المختصر يتطلب قائمة أو صفًا أو مجموعة أو نصًا للتكرار".into()),
                };

                let mut result = Vec::new();
                for item in items {
                    self.tick()?;
                    self.scopes.push(HashMap::from([(var.clone(), item)]));

                    let include = if let Some(cond) = condition {
                        match self.eval(cond)? {
                            Value::Bool(b) => b,
                            _ => {
                                self.scopes.pop();
                                return Err("شرط التوليد المختصر يجب أن يكون قيمة منطقية".into());
                            }
                        }
                    } else {
                        true
                    };

                    if include {
                        let val = self.eval(expr)?;
                        result.push(val);
                        if result.len() > max_list_size() {
                            self.scopes.pop();
                            return Err("القائمة الناتجة عن التوليد المختصر تجاوزت الحد الأقصى".into());
                        }
                    }

                    self.scopes.pop();
                }
                Ok(Value::list(result))
            }
            Expr::AssignIndex(name, index, expr) => {
                let key = self.eval(index)?;
                let value = self.eval(expr)?;
                let target = self.get_variable(name)?;
                match target {
                    Value::List(items) => {
                        let idx = checked_index(key)?;
                        let mut borrowed = items.borrow_mut();
                        if idx >= borrowed.len() {
                            Err(format!("الفهرس {} خارج حدود القائمة", idx))
                        } else {
                            borrowed[idx] = value.clone();
                            Ok(value)
                        }
                    }
                    Value::Map(items) => {
                        let key = checked_key(key)?;
                        let mut borrowed = items.borrow_mut();
                        if let Some((_, existing)) = borrowed.iter_mut().find(|(name, _)| name == &key) {
                            *existing = value.clone();
                        } else {
                            if borrowed.len() >= max_list_size() { return Err("القاموس تجاوز الحد الأقصى".into()); }
                            borrowed.push((key, value.clone()));
                        }
                        Ok(value)
                    }
                    Value::Instance { fields, .. } => {
                        let key = checked_key(key)?;
                        let mut borrowed = fields.borrow_mut();
                        if let Some((_, existing)) = borrowed.iter_mut().find(|(name, _)| name == &key) {
                            *existing = value.clone();
                        } else {
                            borrowed.push((key, value.clone()));
                        }
                        Ok(value)
                    }
                    _ => Err("إسناد عنصر يتطلب متغير قائمة أو قاموس".into()),
                }
            }
            Expr::Unary(op, expr) => {
                let value = self.eval(expr)?;
                match (op, value) {
                    (Op::Negate, Value::Number(n)) => finite_number(-n),
                    (Op::Not, Value::Bool(b)) => Ok(Value::Bool(!b)),
                    _ => Err("نوع قيمة غير صالح للعملية الأحادية".into()),
                }
            }
            Expr::Binary(left, Op::And, right) => {
                let lhs = self.eval_bool(left)?;
                if !lhs { return Ok(Value::Bool(false)); }
                Ok(Value::Bool(self.eval_bool(right)?))
            }
            Expr::Binary(left, Op::Or, right) => {
                let lhs = self.eval_bool(left)?;
                if lhs { return Ok(Value::Bool(true)); }
                Ok(Value::Bool(self.eval_bool(right)?))
            }
            Expr::Binary(left, op, right) => {
                let lhs = self.eval(left)?;
                let rhs = self.eval(right)?;
                self.binary(lhs, *op, rhs)
            }
            Expr::Call(name, args) => self.call(name, args),
            Expr::GetProperty(target, prop) => self.eval_get_property(target, prop),
            Expr::SetProperty(target, prop, expr) => self.eval_set_property(target, prop, expr),
            Expr::MethodCall(target, method_name, args) => self.eval_method_call(target, method_name, args),
            Expr::Lambda(params, body) => {
                let mut captured = Vec::new();
                for scope in self.scopes.iter().skip(1) {
                    for (k, v) in scope {
                        if let Some((_, existing)) = captured.iter_mut().find(|(ek, _): &&mut (String, Value)| ek == k) {
                            *existing = v.clone();
                        } else {
                            captured.push((k.clone(), v.clone()));
                        }
                    }
                }
                Ok(Value::Lambda {
                    params: params.clone(),
                    body: body.clone(),
                    captured,
                })
            }
            Expr::Spanned(_, _, _) => unreachable!(),
        }
    }

    fn find_class_method(&self, start_class: &str, method_name: &str) -> Result<Option<(String, Function)>, String> {
        let mut current = Some(start_class.to_string());
        let mut depth = 0;
        while let Some(cname) = current {
            depth += 1;
            if depth > 32 {
                return Err("تجاوز حد عمق الوراثة بين الأصناف (قد توجد حلقة وراثة)".into());
            }
            let cdef = self.classes.get(&cname).ok_or_else(|| format!("تعريف الصنف '{}' غير موجود", cname))?;
            if let Some(m) = cdef.methods.iter().find(|m| m.name == method_name).cloned() {
                return Ok(Some((cname, m)));
            }
            current = cdef.parent.clone();
        }
        Ok(None)
    }

    fn find_class_constructor(&self, start_class: &str) -> Result<Option<(String, Function)>, String> {
        let mut current = Some(start_class.to_string());
        let mut depth = 0;
        while let Some(cname) = current {
            depth += 1;
            if depth > 32 {
                return Err("تجاوز حد عمق الوراثة بين الأصناف".into());
            }
            let cdef = self.classes.get(&cname).ok_or_else(|| format!("تعريف الصنف '{}' غير موجود", cname))?;
            if let Some(m) = cdef.methods.iter().find(|m| m.name == "بناء" || m.name == "إنشاء" || m.name == "تهيئة").cloned() {
                return Ok(Some((cname, m)));
            }
            current = cdef.parent.clone();
        }
        Ok(None)
    }

    fn collect_class_method_names(&self, start_class: &str) -> Vec<String> {
        let mut names = Vec::new();
        let mut current = Some(start_class.to_string());
        let mut depth = 0;
        while let Some(cname) = current {
            depth += 1;
            if depth > 32 { break; }
            if let Some(cdef) = self.classes.get(&cname) {
                for m in &cdef.methods {
                    if !names.contains(&m.name) {
                        names.push(m.name.clone());
                    }
                }
                current = cdef.parent.clone();
            } else {
                break;
            }
        }
        names
    }

    #[inline(never)]
    fn invoke_method(&mut self, self_val: Value, owner_class: &str, method: &Function, evaluated_args: Vec<Value>) -> Result<Value, String> {
        let min_params = method.defaults.iter().filter(|d| d.is_none()).count();
        let max_params = if method.vararg.is_some() { usize::MAX } else { method.params.len() };
        if evaluated_args.len() < min_params || evaluated_args.len() > max_params {
            if min_params == method.params.len() && method.vararg.is_none() {
                return Err(format!("الطريقة '{}.{}' تتوقع {} معاملات، استلمت {}",
                    owner_class, method.name, method.params.len(), evaluated_args.len()));
            } else if method.vararg.is_some() {
                return Err(format!("الطريقة '{}.{}' تتوقع على الأقل {} معاملات، استلمت {}",
                    owner_class, method.name, min_params, evaluated_args.len()));
            } else {
                return Err(format!("الطريقة '{}.{}' تتوقع ما بين {} و {} معاملات، استلمت {}",
                    owner_class, method.name, min_params, method.params.len(), evaluated_args.len()));
            }
        }
        let mut full_args = evaluated_args;
        if full_args.len() < method.params.len() {
            for i in full_args.len()..method.params.len() {
                if let Some(Some(default_expr)) = method.defaults.get(i) {
                    let default_val = self.eval(default_expr)?;
                    full_args.push(default_val);
                }
            }
        }
        if self.call_depth >= self.limits.max_call_depth {
            return Err("تجاوز الحد الآمن لعمق استدعاء الدوال".into());
        }
        let mut local = HashMap::new();
        local.insert("هذا".to_string(), self_val.clone());
        local.insert("ذاتي".to_string(), self_val);
        local.insert("__class_owner".to_string(), Value::Text(owner_class.to_string()));
        let positional_count = method.params.len().min(full_args.len());
        for i in 0..positional_count {
            local.insert(method.params[i].clone(), full_args[i].clone());
        }
        if let Some(ref vname) = method.vararg {
            let varargs = if full_args.len() > method.params.len() {
                full_args[method.params.len()..].to_vec()
            } else {
                Vec::new()
            };
            local.insert(vname.clone(), Value::list(varargs));
        }
        let globals = self.scopes[0].clone();
        let previous_scopes = std::mem::replace(&mut self.scopes, vec![globals, local]);
        self.call_depth += 1;
        let result = self.execute_statements(&method.body, false);
        self.call_depth -= 1;
        let updated_globals = self.scopes[0].clone();
        self.scopes = previous_scopes;
        self.scopes[0] = updated_globals;
        match result? {
            Flow::Return(value) => Ok(value),
            Flow::Next => Ok(Value::Null),
            Flow::Break | Flow::Continue => Err("تحكم حلقة خارج الحلقة في الطريقة".into()),
        }
    }

    #[inline(never)]
    fn invoke_lambda(&mut self, params: &[String], vararg: Option<&str>, body: &[Stmt], captured: &[(String, Value)], evaluated_args: Vec<Value>) -> Result<Value, String> {
        let min_params = params.len();
        if vararg.is_none() && evaluated_args.len() != min_params {
            return Err(format!("الدالة تتوقع {} معاملات، استلمت {}", min_params, evaluated_args.len()));
        }
        if vararg.is_some() && evaluated_args.len() < min_params {
            return Err(format!("الدالة تتوقع على الأقل {} معاملات، استلمت {}", min_params, evaluated_args.len()));
        }
        if self.call_depth >= self.limits.max_call_depth {
            return Err("تجاوز الحد الآمن لعمق استدعاء الدوال".into());
        }
        let mut local = HashMap::new();
        for (k, v) in captured {
            local.insert(k.clone(), v.clone());
        }
        let positional_count = params.len().min(evaluated_args.len());
        for i in 0..positional_count {
            local.insert(params[i].clone(), evaluated_args[i].clone());
        }
        if let Some(vname) = vararg {
            let varargs = if evaluated_args.len() > params.len() {
                evaluated_args[params.len()..].to_vec()
            } else {
                Vec::new()
            };
            local.insert(vname.to_string(), Value::list(varargs));
        }
        let globals = self.scopes[0].clone();
        let previous_scopes = std::mem::replace(&mut self.scopes, vec![globals, local]);
        self.call_depth += 1;
        let result = self.execute_statements(body, false);
        self.call_depth -= 1;
        let updated_globals = self.scopes[0].clone();
        self.scopes = previous_scopes;
        self.scopes[0] = updated_globals;
        match result? {
            Flow::Return(value) => Ok(value),
            Flow::Next => Ok(Value::Null),
            Flow::Break | Flow::Continue => Err("تحكم حلقة خارج الحلقة في الدالة".into()),
        }
    }

    #[inline(never)]
    fn eval_get_property(&mut self, target: &Expr, prop: &str) -> Result<Value, String> {
        let value = self.eval(target)?;
        match value {
            Value::Instance { class_name: _, ref fields } => {
                let borrowed = fields.borrow();
                if let Some((_, val)) = borrowed.iter().find(|(k, _)| k == prop) {
                    return Ok(val.clone());
                }
                let available: Vec<&str> = borrowed.iter().map(|(k, _)| k.as_str()).collect();
                Err(crate::diagnostics::suggest_dict_key_error(prop, &available))
            }
            Value::Text(ref text) => match prop {
                "طول" => Ok(Value::Number(text.chars().count() as f64)),
                _ => Err(format!("خاصية '{}' غير معروفة للنصوص", prop)),
            },
            Value::List(ref items) => match prop {
                "طول" => Ok(Value::Number(items.borrow().len() as f64)),
                _ => Err(format!("خاصية '{}' غير معروفة للقوائم", prop)),
            },
            Value::Tuple(ref items) => match prop {
                "طول" => Ok(Value::Number(items.len() as f64)),
                _ => Err(format!("خاصية '{}' غير معروفة للصفوف", prop)),
            },
            Value::Set(ref items) => match prop {
                "طول" | "حجم" => Ok(Value::Number(items.borrow().len() as f64)),
                _ => Err(format!("خاصية '{}' غير معروفة للمجموعات", prop)),
            },
            Value::Map(ref pairs) => match prop {
                "طول" | "حجم" => Ok(Value::Number(pairs.borrow().len() as f64)),
                _ => Err(format!("خاصية '{}' غير معروفة للقواميس", prop)),
            },
            Value::Module { ref name, ref exports } => {
                let borrowed = exports.borrow();
                if let Some((_, val)) = borrowed.iter().find(|(k, _)| k == prop) {
                    return Ok(val.clone());
                }
                let norm = crate::diagnostics::normalize_arabic(name);
                if matches!(norm.as_str(), "رياضيات" | "math") {
                    if prop == "ط" || prop == "قيمة_ط" {
                        return Ok(Value::Number(std::f64::consts::PI));
                    }
                    if prop == "هـ" || prop == "قيمة_هـ" {
                        return Ok(Value::Number(std::f64::consts::E));
                    }
                }
                Err(format!("الخاصية '{}' غير موجودة في الوحدة '{}'", prop, name))
            }
            _ => Err("الوصول للخصائص عبر '.' يتطلب كائنًا أو بنية بيانات".into()),
        }
    }

    #[inline(never)]
    fn eval_set_property(&mut self, target: &Expr, prop: &str, expr: &Expr) -> Result<Value, String> {
        let obj = self.eval(target)?;
        let new_val = self.eval(expr)?;
        match obj {
            Value::Instance { fields, .. } => {
                let mut borrowed = fields.borrow_mut();
                if let Some((_, val)) = borrowed.iter_mut().find(|(k, _)| k == prop) {
                    *val = new_val.clone();
                } else {
                    borrowed.push((prop.to_string(), new_val.clone()));
                }
                Ok(new_val)
            }
            _ => Err("إسناد الخصائص عبر '.' يتطلب كائنًا".into()),
        }
    }

    #[inline(never)]
    fn eval_method_call(&mut self, target: &Expr, method_name: &str, args: &[Expr]) -> Result<Value, String> {
        if method_name == "\u{0}استدعاء" {
            let callee = self.eval(target)?;
            let mut evaluated_args = Vec::with_capacity(args.len());
            for a in args { evaluated_args.push(self.eval(a)?); }
            return match callee {
                Value::Lambda { params, body, captured } => {
                    let span = self.current_span;
                    self.call_stack.push(("<دالة>".to_string(), span));
                    let res = self.invoke_lambda(&params, None, &body, &captured, evaluated_args);
                    if res.is_ok() { self.call_stack.pop(); }
                    res
                }
                _ => Err("الاستدعاء يحتاج إلى دالة".into()),
            };
        }
        if let Expr::Variable(v) = target.unwrap_spanned() {
            if v == "أصل" || v == "الأصل" {
                let self_val = self.get_variable("هذا").map_err(|_| "لا يمكن استخدام 'أصل' خارج طريقة صنف".to_string())?;
                let owner_class = match self.get_variable("__class_owner") {
                    Ok(Value::Text(s)) => s,
                    _ => match &self_val {
                        Value::Instance { class_name, .. } => class_name.clone(),
                        _ => return Err("لا يمكن استخدام 'أصل' خارج كائن".into()),
                    },
                };
                let cdef = self.classes.get(&owner_class).ok_or_else(|| format!("تعريف الصنف '{}' غير موجود", owner_class))?;
                let parent_name = cdef.parent.clone().ok_or_else(|| format!("الصنف '{}' لا يرث من أي صنف أب", owner_class))?;
                let mut evaluated_args = Vec::with_capacity(args.len());
                for a in args {
                    evaluated_args.push(self.eval(a)?);
                }
                let (found_owner, method) = if method_name == "بناء" || method_name == "إنشاء" || method_name == "تهيئة" {
                    self.find_class_constructor(&parent_name)?.ok_or_else(|| format!("الصنف الأب '{}' لا يملك دالة بناء", parent_name))?
                } else {
                    self.find_class_method(&parent_name, method_name)?.ok_or_else(|| format!("الطريقة '{}' غير معرفة في الصنف الأب '{}'", method_name, parent_name))?
                };
                let span = self.current_span;
                self.call_stack.push((format!("{}.{}", found_owner, method.name), span));
                let res = self.invoke_method(self_val, &found_owner, &method, evaluated_args);
                if res.is_ok() {
                    self.call_stack.pop();
                }
                return res;
            }
        }

        let obj = self.eval(target)?;
        let mut evaluated_args = Vec::with_capacity(args.len());
        for a in args {
            evaluated_args.push(self.eval(a)?);
        }

        match obj {
            Value::Instance { class_name, fields } => {
                if class_name == "ملف" {
                    let path = fields.borrow().iter().find(|(k, _)| k == "مسار").map(|(_, v)| v.clone());
                    let path_str = match path {
                        Some(Value::Text(ref s)) => s.clone(),
                        _ => return Err("ملف غير صالح: لا يوجد مسار".into()),
                    };
                    return match method_name {
                        "اقرأ" | "اقرا" | "read" => {
                            let contents = std::fs::read_to_string(&path_str)
                                .map_err(|e| format!("فشل قراءة الملف '{}': {}", path_str, e))?;
                            Ok(Value::Text(contents))
                        }
                        "اكتب" | "write" if evaluated_args.len() == 1 => {
                            let text = match &evaluated_args[0] {
                                Value::Text(s) => s.clone(),
                                other => other.to_string(),
                            };
                            std::fs::write(&path_str, text)
                                .map_err(|e| format!("فشل الكتابة إلى الملف '{}': {}", path_str, e))?;
                            Ok(Value::Bool(true))
                        }
                        "ألحق" | "الحق" | "append" if evaluated_args.len() == 1 => {
                            use std::io::Write;
                            let text = match &evaluated_args[0] {
                                Value::Text(s) => s.clone(),
                                other => other.to_string(),
                            };
                            let mut file = std::fs::OpenOptions::new()
                                .create(true).append(true).open(&path_str)
                                .map_err(|e| format!("فشل فتح الملف للإلحاق '{}': {}", path_str, e))?;
                            file.write_all(text.as_bytes())
                                .map_err(|e| format!("فشل الإلحاق بالملف '{}': {}", path_str, e))?;
                            Ok(Value::Bool(true))
                        }
                        "أغلق" | "اغلاق" | "close" => {
                            if let Some((_, v)) = fields.borrow_mut().iter_mut().find(|(k, _)| k == "مفتوح") {
                                *v = Value::Bool(false);
                            }
                            Ok(Value::Null)
                        }
                        "ادخل" | "__enter__" => Ok(Value::Instance { class_name, fields }),
                        "اخرج" | "__exit__" => {
                            if let Some((_, v)) = fields.borrow_mut().iter_mut().find(|(k, _)| k == "مفتوح") {
                                *v = Value::Bool(false);
                            }
                            Ok(Value::Null)
                        }
                        _ => Err(format!("الطريقة '{}' غير معروفة لكائن الملف", method_name)),
                    };
                }
                let (owner_class, method) = match self.find_class_method(&class_name, method_name)? {
                    Some(found) => found,
                    None => {
                        let all_names = self.collect_class_method_names(&class_name);
                        let method_names: Vec<&str> = all_names.iter().map(|s| s.as_str()).collect();
                        return Err(crate::diagnostics::suggest_function_error(method_name, &method_names));
                    }
                };
                let self_val = Value::Instance { class_name, fields };
                let span = self.current_span;
                self.call_stack.push((format!("{}.{}", owner_class, method.name), span));
                let res = self.invoke_method(self_val, &owner_class, &method, evaluated_args);
                if res.is_ok() {
                    self.call_stack.pop();
                }
                res
            }
            Value::Text(text) => {
                match method_name {
                    "طول" if evaluated_args.is_empty() => Ok(Value::Number(text.chars().count() as f64)),
                    "تحتوي" if evaluated_args.len() == 1 => match &evaluated_args[0] {
                        Value::Text(sub) => Ok(Value::Bool(text.contains(sub))),
                        _ => Err("طريقة تحتوي تتطلب نصاً للبحث".into()),
                    },
                    "تقسيم" if evaluated_args.len() == 1 => match &evaluated_args[0] {
                        Value::Text(delim) => {
                            let parts: Vec<Value> = text.split(delim).map(|s| Value::Text(s.to_string())).collect();
                            Ok(Value::list(parts))
                        }
                        _ => Err("طريقة تقسيم تتطلب فاصلاً نصياً".into()),
                    },
                    "عكس" if evaluated_args.is_empty() => Ok(Value::Text(text.chars().rev().collect())),
                    "أحرف_كبيرة" if evaluated_args.is_empty() => Ok(Value::Text(text.to_uppercase())),
                    "أحرف_صغيرة" if evaluated_args.is_empty() => Ok(Value::Text(text.to_lowercase())),
                    "استبدل" | "أعد" if evaluated_args.len() == 2 => match (&evaluated_args[0], &evaluated_args[1]) {
                        (Value::Text(from), Value::Text(to)) => Ok(Value::Text(text.replace(from, to))),
                        _ => Err("طريقة استبدل تتطلب نصين (القديم والجديد)".into()),
                    },
                    _ => Err(format!("الطريقة '{}' غير مدعومة للنصوص", method_name)),
                }
            }
            Value::List(items) => {
                match method_name {
                    "طول" if evaluated_args.is_empty() => Ok(Value::Number(items.borrow().len() as f64)),
                    "أضف" | "اضف" | "ألحق" | "الحق" if evaluated_args.len() == 1 => {
                        let mut borrowed = items.borrow_mut();
                        if borrowed.len() >= max_list_size() {
                            return Err("القائمة تجاوزت الحد الأقصى".into());
                        }
                        borrowed.push(evaluated_args[0].clone());
                        drop(borrowed);
                        Ok(Value::List(items.clone()))
                    }
                    "احذف" if evaluated_args.len() == 1 => {
                        let idx = checked_index(evaluated_args[0].clone())?;
                        let mut borrowed = items.borrow_mut();
                        if idx >= borrowed.len() {
                            return Err(format!("فهرس الحذف {} خارج حدود القائمة", idx));
                        }
                        let removed = borrowed.remove(idx);
                        Ok(removed)
                    }
                    "أدرج" | "ادرج" if evaluated_args.len() == 2 => {
                        let idx = checked_index(evaluated_args[0].clone())?;
                        let mut borrowed = items.borrow_mut();
                        if idx > borrowed.len() {
                            return Err(format!("فهرس الإدراج {} خارج حدود القائمة", idx));
                        }
                        if borrowed.len() >= max_list_size() {
                            return Err("القائمة تجاوزت الحد الأقصى".into());
                        }
                        borrowed.insert(idx, evaluated_args[1].clone());
                        drop(borrowed);
                        Ok(Value::List(items.clone()))
                    }
                    "مسح" if evaluated_args.is_empty() => {
                        items.borrow_mut().clear();
                        Ok(Value::List(items.clone()))
                    }
                    "نسخ" if evaluated_args.is_empty() => {
                        let copy = items.borrow().clone();
                        Ok(Value::list(copy))
                    }
                    "عكس" if evaluated_args.is_empty() => {
                        let mut rev = items.borrow().clone();
                        rev.reverse();
                        Ok(Value::list(rev))
                    }
                    "فرز" if evaluated_args.is_empty() => {
                        let mut sorted = items.borrow().clone();
                        sorted.sort_by(|a, b| match (a, b) {
                            (Value::Number(x), Value::Number(y)) => x.partial_cmp(y).unwrap_or(std::cmp::Ordering::Equal),
                            (Value::Text(x), Value::Text(y)) => x.cmp(y),
                            _ => std::cmp::Ordering::Equal,
                        });
                        Ok(Value::list(sorted))
                    }
                    "مجموع" if evaluated_args.is_empty() => {
                        let mut sum = 0.0;
                        for it in items.borrow().iter() {
                            match it {
                                Value::Number(n) => sum += n,
                                _ => return Err("طريقة مجموع تتطلب قائمة أرقام".into()),
                            }
                        }
                        Ok(Value::Number(sum))
                    }
                    "طبّق" | "طبق" if evaluated_args.len() == 1 => match &evaluated_args[0] {
                        Value::Lambda { params, body, captured } => {
                            let snapshot = items.borrow().clone();
                            let mut mapped = Vec::with_capacity(snapshot.len());
                            for item in snapshot {
                                mapped.push(self.invoke_lambda(params, None, body, captured, vec![item])?);
                            }
                            Ok(Value::list(mapped))
                        }
                        _ => Err("طريقة طبّق تتطلب دالة كمعامل".into()),
                    },
                    "رشّح" | "رشح" if evaluated_args.len() == 1 => match &evaluated_args[0] {
                        Value::Lambda { params, body, captured } => {
                            let snapshot = items.borrow().clone();
                            let mut filtered = Vec::new();
                            for item in snapshot {
                                match self.invoke_lambda(params, None, body, captured, vec![item.clone()])? {
                                    Value::Bool(true) => filtered.push(item),
                                    Value::Bool(false) => {}
                                    _ => return Err("دالة الترشيح في رشّح يجب أن ترجع قيمة منطقية".into()),
                                }
                            }
                            Ok(Value::list(filtered))
                        }
                        _ => Err("طريقة رشّح تتطلب دالة كمعامل".into()),
                    },
                    "اختزل" if evaluated_args.len() == 2 => match &evaluated_args[1] {
                        Value::Lambda { params, body, captured } => {
                            let snapshot = items.borrow().clone();
                            let mut acc = evaluated_args[0].clone();
                            for item in snapshot {
                                acc = self.invoke_lambda(params, None, body, captured, vec![acc, item])?;
                            }
                            Ok(acc)
                        }
                        _ => Err("طريقة اختزل تتطلب قيمة ابتدائية ودالة ثنائية".into()),
                    },
                    "تمديد" if evaluated_args.len() == 1 => match &evaluated_args[0] {
                        Value::List(other) => {
                            let other_borrowed = other.borrow();
                            let mut borrowed = items.borrow_mut();
                            if borrowed.len() + other_borrowed.len() > max_list_size() {
                                return Err("القائمة تجاوزت الحد الأقصى".into());
                            }
                            borrowed.extend(other_borrowed.clone());
                            drop(borrowed);
                            drop(other_borrowed);
                            Ok(Value::List(items.clone()))
                        }
                        _ => Err("طريقة تمديد تتطلب قائمة كمعامل".into()),
                    },
                    _ => Err(format!("الطريقة '{}' غير مدعومة للقوائم", method_name)),
                }
            }
            Value::Map(pairs) => {
                match method_name {
                    "طول" | "حجم" if evaluated_args.is_empty() => Ok(Value::Number(pairs.borrow().len() as f64)),
                    "مفاتيح" if evaluated_args.is_empty() => {
                        let keys = pairs.borrow().iter().map(|(k, _)| Value::Text(k.clone())).collect();
                        Ok(Value::list(keys))
                    }
                    "قيم" if evaluated_args.is_empty() => {
                        let vals = pairs.borrow().iter().map(|(_, v)| v.clone()).collect();
                        Ok(Value::list(vals))
                    }
                    "احصل" if evaluated_args.len() == 1 || evaluated_args.len() == 2 => {
                        let key = match &evaluated_args[0] {
                            Value::Text(k) => k.clone(),
                            _ => return Err("طريقة احصل تتطلب مفتاحًا نصيًا".into()),
                        };
                        let default_val = if evaluated_args.len() == 2 { evaluated_args[1].clone() } else { Value::Null };
                        let borrowed = pairs.borrow();
                        if let Some((_, v)) = borrowed.iter().find(|(k, _)| k == &key) {
                            Ok(v.clone())
                        } else {
                            Ok(default_val)
                        }
                    }
                    "احذف" if evaluated_args.len() == 1 => {
                        let key = match &evaluated_args[0] {
                            Value::Text(k) => k.clone(),
                            _ => return Err("طريقة احذف في القاموس تتطلب مفتاحًا نصيًا".into()),
                        };
                        let mut borrowed = pairs.borrow_mut();
                        if let Some(pos) = borrowed.iter().position(|(k, _)| k == &key) {
                            let (_, val) = borrowed.remove(pos);
                            Ok(val)
                        } else {
                            Err(format!("المفتاح '{}' غير موجود في القاموس", key))
                        }
                    }
                    "أضف" | "عيّن" if evaluated_args.len() == 2 => {
                        let key = match &evaluated_args[0] {
                            Value::Text(k) => k.clone(),
                            _ => return Err("المفتاح يجب أن يكون نصًا".into()),
                        };
                        let mut borrowed = pairs.borrow_mut();
                        if let Some((_, v)) = borrowed.iter_mut().find(|(k, _)| k == &key) {
                            *v = evaluated_args[1].clone();
                        } else {
                            borrowed.push((key, evaluated_args[1].clone()));
                        }
                        drop(borrowed);
                        Ok(Value::Map(pairs.clone()))
                    }
                    "مسح" if evaluated_args.is_empty() => {
                        pairs.borrow_mut().clear();
                        Ok(Value::Map(pairs.clone()))
                    }
                    "نسخ" if evaluated_args.is_empty() => {
                        let copy = pairs.borrow().clone();
                        Ok(Value::map(copy))
                    }
                    "يحتوي" | "تحتوي" if evaluated_args.len() == 1 => {
                        let key = match &evaluated_args[0] {
                            Value::Text(k) => k,
                            _ => return Err("طريقة يحتوي في القاموس تتطلب مفتاحًا نصيًا".into()),
                        };
                        Ok(Value::Bool(pairs.borrow().iter().any(|(k, _)| k == key)))
                    }
                    "عناصر" if evaluated_args.is_empty() => {
                        let items: Vec<Value> = pairs.borrow().iter()
                            .map(|(k, v)| Value::Tuple(vec![Value::Text(k.clone()), v.clone()]))
                            .collect();
                        Ok(Value::list(items))
                    }
                    _ => Err(format!("الطريقة '{}' غير مدعومة للقواميس", method_name)),
                }
            }
            Value::Module { ref name, ref exports } => {
                let borrowed = exports.borrow();
                if let Some((_, val)) = borrowed.iter().find(|(k, _)| k == method_name) {
                    if let Value::Lambda { params, body, captured } = val {
                        let span = self.current_span;
                        self.call_stack.push((format!("{}.{}", name, method_name), span));
                        let res = self.invoke_lambda(params, None, body, captured, evaluated_args);
                        if res.is_ok() { self.call_stack.pop(); }
                        return res;
                    }
                }
                call_builtin_for_module(name, method_name, evaluated_args)
            }
            Value::Set(items) => {
                match method_name {
                    "طول" | "حجم" if evaluated_args.is_empty() => Ok(Value::Number(items.borrow().len() as f64)),
                    "يحتوي" | "تحتوي" if evaluated_args.len() == 1 => {
                        Ok(Value::Bool(items.borrow().contains(&evaluated_args[0])))
                    }
                    "أضف" | "اضف" | "ألحق" | "الحق" if evaluated_args.len() == 1 => {
                        let mut borrowed = items.borrow_mut();
                        if !borrowed.contains(&evaluated_args[0]) {
                            if borrowed.len() >= max_list_size() {
                                return Err("المجموعة تجاوزت الحد الأقصى".into());
                            }
                            borrowed.push(evaluated_args[0].clone());
                        }
                        drop(borrowed);
                        Ok(Value::Set(items.clone()))
                    }
                    "احذف" if evaluated_args.len() == 1 => {
                        let mut borrowed = items.borrow_mut();
                        borrowed.retain(|x| x != &evaluated_args[0]);
                        drop(borrowed);
                        Ok(Value::Set(items.clone()))
                    }
                    "مسح" if evaluated_args.is_empty() => {
                        items.borrow_mut().clear();
                        Ok(Value::Set(items.clone()))
                    }
                    "نسخ" if evaluated_args.is_empty() => {
                        let copy = items.borrow().clone();
                        Ok(Value::set(copy))
                    }
                    "قائمة" if evaluated_args.is_empty() => {
                        let list = items.borrow().clone();
                        Ok(Value::list(list))
                    }
                    _ => Err(format!("الطريقة '{}' غير مدعومة للمجموعات", method_name)),
                }
            }
            Value::Tuple(items) => {
                match method_name {
                    "طول" | "حجم" if evaluated_args.is_empty() => Ok(Value::Number(items.len() as f64)),
                    "يحتوي" | "تحتوي" if evaluated_args.len() == 1 => {
                        Ok(Value::Bool(items.contains(&evaluated_args[0])))
                    }
                    "ابحث" if evaluated_args.len() == 1 => {
                        let pos = items.iter().position(|x| x == &evaluated_args[0]).map(|i| i as f64).unwrap_or(-1.0);
                        Ok(Value::Number(pos))
                    }
                    _ => Err(format!("الطريقة '{}' غير مدعومة للصفوف", method_name)),
                }
            }
            _ => Err(format!("لا يمكن استدعاء الطريقة '{}' على هذا النوع", method_name)),
        }
    }

    fn binary(&self, lhs: Value, op: Op, rhs: Value) -> Result<Value, String> {
        match op {
            Op::Equal => return Ok(Value::Bool(lhs == rhs)),
            Op::NotEqual => return Ok(Value::Bool(lhs != rhs)),
            Op::In | Op::NotIn => {
                let contains = match &rhs {
                    Value::List(items) => items.borrow().contains(&lhs),
                    Value::Tuple(items) => items.contains(&lhs),
                    Value::Set(items) => items.borrow().contains(&lhs),
                    Value::Text(text) => match &lhs {
                        Value::Text(sub) => text.contains(sub),
                        _ => return Err("التحقق من الوجود في نص يتطلب نصًا فرعيًا".into()),
                    },
                    Value::Map(pairs) => match &lhs {
                        Value::Text(key) => pairs.borrow().iter().any(|(k, _)| k == key),
                        _ => return Err("التحقق من وجود مفتاح في قاموس يتطلب نصًا".into()),
                    },
                    _ => return Err("المعامل 'في' يتطلب قائمة أو صفًا أو مجموعة أو قاموسًا أو نصًا".into()),
                };
                return Ok(Value::Bool(if op == Op::In { contains } else { !contains }));
            }
            Op::Add => {
                return match (lhs, rhs) {
                    (Value::Number(a), Value::Number(b)) => finite_number(a + b),
                    (Value::Text(a), b) => Ok(Value::Text(a + &b.to_string())),
                    (a, Value::Text(b)) => Ok(Value::Text(a.to_string() + &b)),
                    (Value::List(a), Value::List(b)) => {
                        let a_borrowed = a.borrow();
                        let b_borrowed = b.borrow();
                        if a_borrowed.len() + b_borrowed.len() > max_list_size() {
                            return Err("القائمة تجاوزت الحد الأقصى".into());
                        }
                        let mut combined = a_borrowed.clone();
                        combined.extend(b_borrowed.clone());
                        Ok(Value::list(combined))
                    }
                    _ => Err("الجمع يحتاج رقمين أو نصًا أو قائمتين".into()),
                }
            }
            _ => {}
        }
        match (lhs, rhs) {
            (Value::Number(a), Value::Number(b)) => {
                match op {
                    Op::Subtract => finite_number(a - b),
                    Op::Multiply => finite_number(a * b),
                    Op::Power => finite_number(a.powf(b)),
                    Op::Divide if b != 0.0 => finite_number(a / b),
                    Op::Modulo if b != 0.0 => finite_number(a % b),
                    Op::Divide | Op::Modulo => Err("القسمة على صفر ممنوعة".into()),
                    Op::Less => Ok(Value::Bool(a < b)),
                    Op::LessEqual => Ok(Value::Bool(a <= b)),
                    Op::Greater => Ok(Value::Bool(a > b)),
                    Op::GreaterEqual => Ok(Value::Bool(a >= b)),
                    _ => Err("عملية غير صالحة على الأرقام".into()),
                }
            }
            _ => Err("عملية حسابية/مقارنة تحتاج قيمتين رقميتين".into()),
        }
    }

    fn call(&mut self, name: &str, args: &[Expr]) -> Result<Value, String> {
        // تحميل تلقائي لوحدة التوافق (بايثون / جافاسكربت / نماذج الذكاء) عند استخدامها مباشرة
        if matches!(
            name,
            "استورد_بايثون" | "استورد_جافاسكربت" | "مكتبة_بايثون" | "مكتبة_جافاسكربت" | "نموذج_ذكاء" | "عميل_ذكي"
        ) && !self.functions.contains_key(name)
            && !self.classes.contains_key(name)
        {
            let b_tokens = crate::lexer::tokenize(crate::interop::STDLIB_INTEROP)?;
            let b_stmts = crate::parser::parse(b_tokens)?;
            self.execute_statements(&b_stmts, false)?;
        }
        let name: &str = if self.classes.contains_key(name)
            || self.functions.contains_key(name)
            || self.scopes.iter().rev().any(|s| s.contains_key(name))
            || is_builtin(name)
        {
            name
        } else if let Some(canonical) = crate::diagnostics::pure_arabic_to_canonical(name) {
            canonical
        } else {
            name
        };
        if self.classes.contains_key(name) {
            let instance = Value::Instance {
                class_name: name.to_string(),
                fields: std::rc::Rc::new(std::cell::RefCell::new(Vec::new())),
            };
            if let Some((owner_class, ctor)) = self.find_class_constructor(name)? {
                let min_params = ctor.defaults.iter().filter(|d| d.is_none()).count();
                let max_params = if ctor.vararg.is_some() { usize::MAX } else { ctor.params.len() };
                if args.len() < min_params || args.len() > max_params {
                    if min_params == ctor.params.len() && ctor.vararg.is_none() {
                        return Err(format!("دالة بناء الصنف '{}' تتوقع {} معاملات، استلمت {}",
                            name, ctor.params.len(), args.len()));
                    } else if ctor.vararg.is_some() {
                        return Err(format!("دالة بناء الصنف '{}' تتوقع على الأقل {} معاملات، استلمت {}",
                            name, min_params, args.len()));
                    } else {
                        return Err(format!("دالة بناء الصنف '{}' تتوقع ما بين {} و {} معاملات، استلمت {}",
                            name, min_params, ctor.params.len(), args.len()));
                    }
                }
                let mut evaluated_args = Vec::with_capacity(args.len());
                for arg in args {
                    evaluated_args.push(self.eval(arg)?);
                }
                if evaluated_args.len() < ctor.params.len() {
                    for i in evaluated_args.len()..ctor.params.len() {
                        if let Some(Some(default_expr)) = ctor.defaults.get(i) {
                            let default_val = self.eval(default_expr)?;
                            evaluated_args.push(default_val);
                        }
                    }
                }
                let span = self.current_span;
                self.call_stack.push((format!("{}.بناء", owner_class), span));
                let res = self.invoke_method(instance.clone(), &owner_class, &ctor, evaluated_args);
                if res.is_ok() {
                    self.call_stack.pop();
                }
                res?;
            } else if !args.is_empty() {
                return Err(format!("الصنف '{}' ليس له دالة بناء تقبل معاملات", name));
            }
            return Ok(instance);
        }
        if let Some(Value::Lambda { params, body, captured }) = self.scopes.iter().rev().find_map(|s| s.get(name)).cloned() {
            let mut evaluated_args = Vec::with_capacity(args.len());
            for arg in args {
                evaluated_args.push(self.eval(arg)?);
            }
            let span = self.current_span;
            self.call_stack.push((name.to_string(), span));
            let res = self.invoke_lambda(&params, None, &body, &captured, evaluated_args);
            if res.is_ok() {
                self.call_stack.pop();
            }
            return res;
        }
        if !self.functions.contains_key(name) && is_builtin(name) {
            let mut values = Vec::with_capacity(args.len());
            for arg in args { values.push(self.eval(arg)?); }
            return call_builtin(name, values);
        }
        let function = match self.functions.get(name).cloned() {
            Some(f) => f,
            None => {
                let mut func_names: Vec<&str> = self.functions.keys().map(|s| s.as_str()).collect();
                for c in self.classes.keys() {
                    func_names.push(c.as_str());
                }
                return Err(crate::diagnostics::suggest_function_error(name, &func_names));
            }
        };
        let min_params = function.defaults.iter().filter(|d| d.is_none()).count();
        let max_params = if function.vararg.is_some() { usize::MAX } else { function.params.len() };
        if args.len() < min_params || args.len() > max_params {
            if min_params == function.params.len() && function.vararg.is_none() {
                return Err(format!("الدالة '{}' تتوقع {} معاملات، استلمت {}", name, function.params.len(), args.len()));
            } else if function.vararg.is_some() {
                return Err(format!("الدالة '{}' تتوقع على الأقل {} معاملات، استلمت {}", name, min_params, args.len()));
            } else {
                return Err(format!("الدالة '{}' تتوقع ما بين {} و {} معاملات، استلمت {}", name, min_params, function.params.len(), args.len()));
            }
        }
        let mut evaluated_args = Vec::with_capacity(args.len());
        for arg in args {
            evaluated_args.push(self.eval(arg)?);
        }
        if evaluated_args.len() < function.params.len() {
            for i in evaluated_args.len()..function.params.len() {
                if let Some(Some(default_expr)) = function.defaults.get(i) {
                    let default_val = self.eval(default_expr)?;
                    evaluated_args.push(default_val);
                }
            }
        }
        let span = self.current_span;
        self.call_stack.push((name.to_string(), span));
        let res = self.invoke_lambda(&function.params, function.vararg.as_deref(), &function.body, &[], evaluated_args);
        if res.is_ok() {
            self.call_stack.pop();
        }
        res
    }
}

fn finite_number(value: f64) -> Result<Value, String> {
    if value.is_finite() { Ok(Value::Number(value)) }
    else { Err("الناتج الحسابي خارج النطاق المسموح للأعداد".into()) }
}

fn checked_index(index: Value) -> Result<usize, String> {
    match index {
        Value::Number(n) if n.is_finite() && n >= 0.0 && n.fract() == 0.0 && n < usize::MAX as f64 => Ok(n as usize),
        _ => Err("الفهرس يجب أن يكون عددًا صحيحًا غير سالب".into()),
    }
}

pub(crate) fn compute_slice_indices(len: usize, start: Option<i64>, end: Option<i64>, step: Option<i64>) -> Result<Vec<usize>, String> {
    let step_val = step.unwrap_or(1);
    if step_val == 0 {
        return Err("خطوة التقطيع لا يمكن أن تكون صفرًا".into());
    }
    let len_i = len as i64;
    let (start_idx, end_idx) = if step_val > 0 {
        let s = match start {
            Some(s) if s < 0 => (len_i + s).max(0),
            Some(s) => s.min(len_i),
            None => 0,
        };
        let e = match end {
            Some(e) if e < 0 => (len_i + e).max(0),
            Some(e) => e.min(len_i),
            None => len_i,
        };
        (s, e)
    } else {
        let s = match start {
            Some(s) if s < 0 => (len_i + s).max(-1),
            Some(s) => s.min(len_i - 1),
            None => len_i - 1,
        };
        let e = match end {
            Some(e) if e < 0 => (len_i + e).max(-1),
            Some(e) => e.min(len_i),
            None => -1,
        };
        (s, e)
    };

    let mut indices = Vec::new();
    let mut curr = start_idx;
    if step_val > 0 {
        while curr < end_idx {
            if curr >= 0 && curr < len_i {
                indices.push(curr as usize);
            }
            curr += step_val;
        }
    } else {
        while curr > end_idx {
            if curr >= 0 && curr < len_i {
                indices.push(curr as usize);
            }
            curr += step_val;
        }
    }
    Ok(indices)
}

fn checked_key(key: Value) -> Result<String, String> {
    match key {
        Value::Text(s) => Ok(s),
        _ => Err("مفتاح القاموس يجب أن يكون نصًا".into()),
    }
}

fn is_builtin(name: &str) -> bool {
    matches!(name,
        "طول" | "نوع" | "نص" | "عدد" | "أضف" | "اضف" | "ألحق" | "الحق" | "مدى" | "يحتوي" |
        "صف" | "مجموعة" |
        "أي" | "اي" | "كل" | "مرقم" | "سحاب" |
        "جا" | "جتا" | "ظا" | "لوغاريتم" | "لوغ" | "أسي" | "اسي" |
        "ط" | "قيمة_ط" | "هـ" | "قيمة_هـ" | "طابع_زمني" | "خلط" | "عناصر" | "نظام_تشغيل" | "افتح" |
        "مفاتيح" | "قيم" | "احذف" | "قسّم" | "قسم" | "ادمج" | "استبدل" |
        "اقتطع" | "نظّف" | "نظف" | "مطلق" | "جذر" | "قرّب" | "قرب" |
        "أرضية" | "ارضية" | "سقف" | "قوة" |
        "أدنى" | "ادنى" | "أعلى" | "اعلى" | "اقرأ_ملف" | "اكتب_ملف" |
        "تحقق" | "تحقق_يساوي" | "تحقق_صحيح" | "تحقق_خطأ" | "تحقق_خطا" |
        "عكس" | "اعكس" | "فرز" | "مجموع" | "متوسط" | "ابحث" |
        "يبدأ_ب" | "يبدا_ب" | "ينتهي_ب" | "كرر" |
        "أحرف_كبيرة" | "احرف_كبيرة" | "أحرف_صغيرة" | "احرف_صغيرة" |
        "ادخل" | "ملف_موجود" | "ألحق_ملف" | "الحق_ملف" | "الآن" | "الان" | "عدد_صحيح" |
        "عشوائي" | "عدد_عشوائي" | "عنصر_عشوائي" |
        "بيئة" | "بيئه" | "وسائط" |
        "تحليل_json" | "ترميز_json" | "تنسيق" |
        "مجلد_موجود" | "أنشئ_مجلد" | "انشئ_مجلد" | "قائمة_ملفات" | "احذف_ملف" | "مسار_حالي" |
        "اطلب_ويب" | "جلب_ويب" | "طلب_وب" | "جلب" |
        "ترميز_قاعدة64" | "قاعدة64" | "فك_قاعدة64" | "ترميز_url" | "فك_url" |
        "حشو_يمين" | "حشو_الأيمن" | "حشو_يسار" | "حشو_الأيسر" |
        "مضروب" | "عامل" | "قاسم_مشترك" | "مضاعف_مشترك" | "توافيق" | "تباديل" |
        "لوغاريتم10" | "لوغ10" | "لوغاريتم2" | "لوغ2" | "راديان" | "درجات" | "تقارب" |
        "وسيط" | "منوال" | "تباين" | "انحراف_معياري" | "انحراف" | "مدى_إحصائي" |
        "متوسط_هندسي" | "متوسط_توافقي" | "ارتباط" |
        "تاريخ_اليوم" | "اليوم" | "فرق_أيام" | "فرق_ايام" | "أضف_أيام" | "اضف_ايام" | "يوم_الأسبوع" | "يوم_الاسبوع" |
        "تحليل_csv" | "ترميز_csv" |
        "أرسل_tcp" | "ارسل_tcp" | "خادم_ويب" | "خادم_ويب_بسيط" |
        "وضع_المنفذ" | "اكتب_رقمي" | "اقرأ_رقمي" | "اكتب_تماثلي" | "اقرأ_تماثلي" |
        "انتظر_ملي" | "تأخير" | "انتظر_ميكرو" | "وقت_التشغيل" | "نبضة_صوت" |
        "أوقف_صوت" | "تسلسلي_ابدأ" | "تسلسلي_اطبع" | "تسلسلي_متاح" |
        "تسلسلي_اقرأ" | "خريطة_قيمة" | "قيد_قيمة" | "ترجم_أردوينو" | "ترجم_اردوينو" |
        "إعادة_تشغيل" | "اعادة_تشغيل" |
        "أيقونة" | "ايقونة" | "قائمة_الأيقونات" | "قائمة_الايقونات" | "نسق_تصميم" |
        "عنصر_بطاقة" | "عنصر_زر" | "عنصر_إحصائية" | "عنصر_احصائية" |
        "عنصر_مفتاح" | "عنصر_تنبيه" | "عنصر_شارة" | "عنصر_حقل" | "عنصر_شريط_تقدم" |
        "بناء_تطبيق_هاتف" | "تصدير_تطبيق_هاتف" | "بناء_صفحة_ويب" |
        "تصدير_صفحة_ويب" | "تصدير_موقع")
        || crate::stdlib_ext::is_ext_builtin(name)
        || crate::web_framework::is_web_builtin(name)
        || crate::sys_games::is_sys_builtin(name)
        || crate::interop::is_interop_builtin(name)
        || crate::async_rt::is_async_builtin(name)
        || crate::ffi::is_ffi_builtin(name)
        || crate::web_modern::is_web_modern_builtin(name)
}

fn require_args(name: &str, values: &[Value], count: usize) -> Result<(), String> {
    if values.len() == count { Ok(()) }
    else { Err(format!("الدالة '{}' تتوقع {} معاملات، استلمت {}", name, count, values.len())) }
}

fn parse_latin_number(source: &str) -> Result<f64, String> {
    let text = source.trim();
    if text.chars().any(|c| matches!(c, '٠'..='٩' | '۰'..='۹' | '٫')) {
        return Err("استخدم الأرقام اللاتينية 0-9 والنقطة العشرية '.' فقط".into());
    }
    let number: f64 = text.parse().map_err(|_| "لا يمكن تحويل النص إلى رقم".to_string())?;
    if number.is_finite() { Ok(number) } else { Err("الرقم خارج النطاق المسموح".into()) }
}

fn expect_integer(value: &Value) -> Result<f64, String> {
    match value {
        Value::Number(n) if n.is_finite() && n.fract() == 0.0
            && n.abs() <= 9_007_199_254_740_991.0 => Ok(*n),
        _ => Err("مدى تتطلب أعدادًا صحيحة دقيقة ضمن النطاق المسموح".into()),
    }
}

static RNG_STATE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn next_random_u64() -> u64 {
    use std::sync::atomic::Ordering;
    let mut current = RNG_STATE.load(Ordering::Relaxed);
    if current == 0 {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x123456789abcdef0);
        current = nanos ^ 0x9e3779b97f4a7c15;
    }
    let z = current.wrapping_add(0x9e3779b97f4a7c15);
    RNG_STATE.store(z, Ordering::Relaxed);
    let mut v = z;
    v = (v ^ (v >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    v = (v ^ (v >> 27)).wrapping_mul(0x94d049bb133111eb);
    v ^ (v >> 31)
}

fn random_f64() -> f64 {
    (next_random_u64() >> 11) as f64 / ((1u64 << 53) as f64)
}

fn checked_int(value: &Value, fn_name: &str) -> Result<i64, String> {
    match value {
        Value::Number(n) if n.is_finite() && n.fract() == 0.0
            && n.abs() <= 9_007_199_254_740_991.0 => Ok(*n as i64),
        _ => Err(format!("الدالة '{}' تتطلب أعدادًا صحيحة", fn_name)),
    }
}

fn call_builtin(name: &str, args: Vec<Value>) -> Result<Value, String> {
    let name = crate::diagnostics::pure_arabic_to_canonical(name).unwrap_or(name);
    match name {
        "تحقق" => {
            require_args(name, &args, 1)?;
            match args[0] {
                Value::Bool(true) => Ok(Value::Bool(true)),
                Value::Bool(false) => Err("فشل التحقق: الشرط غير صحيح".into()),
                _ => Err("تحقق تتطلب قيمة منطقية".into()),
            }
        }
        "تحقق_يساوي" => {
            require_args(name, &args, 2)?;
            if args[0] == args[1] { Ok(Value::Bool(true)) }
            else { Err(format!("فشل التحقق: المتوقع {} لكن الفعلي {}", args[1], args[0])) }
        }
        "تحقق_صحيح" => {
            require_args(name, &args, 1)?;
            match args[0] {
                Value::Bool(true) => Ok(Value::Bool(true)),
                Value::Bool(false) => Err("فشل التحقق: المتوقع صحيح ولكن وجد خطأ".into()),
                _ => Err("تحقق_صحيح تتطلب قيمة منطقية".into()),
            }
        }
        "تحقق_خطأ" | "تحقق_خطا" => {
            require_args(name, &args, 1)?;
            match args[0] {
                Value::Bool(false) => Ok(Value::Bool(true)),
                Value::Bool(true) => Err("فشل التحقق: المتوقع خطأ ولكن وجد صحيح".into()),
                _ => Err("تحقق_خطأ تتطلب قيمة منطقية".into()),
            }
        }
        "أي" | "اي" => {
            require_args(name, &args, 1)?;
            let has_any = match &args[0] {
                Value::List(items) => items.borrow().iter().any(|v| v.is_truthy()),
                Value::Tuple(items) => items.iter().any(|v| v.is_truthy()),
                Value::Set(items) => items.borrow().iter().any(|v| v.is_truthy()),
                Value::Text(text) => !text.is_empty(),
                _ => return Err("أي تتطلب قائمة أو صفًا أو مجموعة أو نصًا".into()),
            };
            Ok(Value::Bool(has_any))
        }
        "كل" => {
            require_args(name, &args, 1)?;
            let all = match &args[0] {
                Value::List(items) => items.borrow().iter().all(|v| v.is_truthy()),
                Value::Tuple(items) => items.iter().all(|v| v.is_truthy()),
                Value::Set(items) => items.borrow().iter().all(|v| v.is_truthy()),
                Value::Text(text) => !text.is_empty(),
                _ => return Err("كل تتطلب قائمة أو صفًا أو مجموعة أو نصًا".into()),
            };
            Ok(Value::Bool(all))
        }
        "مرقم" => {
            require_args(name, &args, 1)?;
            let pairs: Vec<Value> = match &args[0] {
                Value::List(items) => items.borrow().iter().enumerate()
                    .map(|(i, v)| Value::Tuple(vec![Value::Number(i as f64), v.clone()]))
                    .collect(),
                Value::Tuple(items) => items.iter().enumerate()
                    .map(|(i, v)| Value::Tuple(vec![Value::Number(i as f64), v.clone()]))
                    .collect(),
                Value::Text(text) => text.chars().enumerate()
                    .map(|(i, c)| Value::Tuple(vec![Value::Number(i as f64), Value::Text(c.to_string())]))
                    .collect(),
                _ => return Err("مرقم تتطلب قائمة أو صفًا أو نصًا".into()),
            };
            Ok(Value::list(pairs))
        }
        "سحاب" => {
            require_args(name, &args, 2)?;
            let items1: Vec<Value> = match &args[0] {
                Value::List(items) => items.borrow().clone(),
                Value::Tuple(items) => items.clone(),
                Value::Text(text) => text.chars().map(|c| Value::Text(c.to_string())).collect(),
                _ => return Err("سحاب تتطلب قائمتين أو صفين أو نصين".into()),
            };
            let items2: Vec<Value> = match &args[1] {
                Value::List(items) => items.borrow().clone(),
                Value::Tuple(items) => items.clone(),
                Value::Text(text) => text.chars().map(|c| Value::Text(c.to_string())).collect(),
                _ => return Err("سحاب تتطلب قائمتين أو صفين أو نصين".into()),
            };
            let zipped: Vec<Value> = items1.into_iter().zip(items2.into_iter())
                .map(|(a, b)| Value::Tuple(vec![a, b]))
                .collect();
            Ok(Value::list(zipped))
        }
        "طول" => {
            require_args(name, &args, 1)?;
            match &args[0] {
                Value::List(items) => Ok(Value::Number(items.borrow().len() as f64)),
                Value::Tuple(items) => Ok(Value::Number(items.len() as f64)),
                Value::Set(items) => Ok(Value::Number(items.borrow().len() as f64)),
                Value::Text(text) => Ok(Value::Number(text.chars().count() as f64)),
                Value::Map(items) => Ok(Value::Number(items.borrow().len() as f64)),
                Value::Instance { fields, .. } => Ok(Value::Number(fields.borrow().len() as f64)),
                _ => Err("طول يقبل قائمة أو نص أو قاموس أو كائن أو صف أو مجموعة".into()),
            }
        }
        "نوع" => {
            require_args(name, &args, 1)?;
            let kind = match &args[0] {
                Value::Number(_) => "رقم".to_string(),
                Value::Text(_) => "نص".to_string(),
                Value::Bool(_) => "منطقي".to_string(),
                Value::Null => "لاشيء".to_string(),
                Value::List(_) => "قائمة".to_string(),
                Value::Tuple(_) => "صف".to_string(),
                Value::Set(_) => "مجموعة".to_string(),
                Value::Map(_) => "قاموس".to_string(),
                Value::Instance { class_name, .. } => class_name.clone(),
                Value::Module { .. } => "وحدة".to_string(),
                Value::Lambda { .. } => "دالة".to_string(),
            };
            Ok(Value::Text(kind))
        }
        "نص" => {
            require_args(name, &args, 1)?;
            Ok(Value::Text(args[0].to_string()))
        }
        "عدد" => {
            require_args(name, &args, 1)?;
            match &args[0] {
                Value::Number(n) => Ok(Value::Number(*n)),
                Value::Text(s) => Ok(Value::Number(parse_latin_number(s)?)),
                _ => Err("عدد يقبل رقمًا أو نصًا رقميًا".into()),
            }
        }
        "صف" => {
            if args.is_empty() {
                Ok(Value::Tuple(Vec::new()))
            } else if args.len() == 1 {
                match &args[0] {
                    Value::List(items) => Ok(Value::Tuple(items.borrow().clone())),
                    Value::Tuple(items) => Ok(Value::Tuple(items.clone())),
                    Value::Set(items) => Ok(Value::Tuple(items.borrow().clone())),
                    other => Ok(Value::Tuple(vec![other.clone()])),
                }
            } else {
                Ok(Value::Tuple(args))
            }
        }
        "مجموعة" => {
            if args.is_empty() {
                Ok(Value::set(Vec::new()))
            } else if args.len() == 1 {
                match &args[0] {
                    Value::List(items) => Ok(Value::set(items.borrow().clone())),
                    Value::Tuple(items) => Ok(Value::set(items.clone())),
                    Value::Set(items) => Ok(Value::Set(items.clone())),
                    other => Ok(Value::set(vec![other.clone()])),
                }
            } else {
                Ok(Value::set(args))
            }
        }
        "أضف" | "اضف" | "ألحق" | "الحق" => {
            require_args(name, &args, 2)?;
            match &args[0] {
                Value::List(items) => {
                    let mut borrowed = items.borrow_mut();
                    if borrowed.len() >= max_list_size() { return Err("القائمة تجاوزت الحد الأقصى".into()); }
                    borrowed.push(args[1].clone());
                    drop(borrowed);
                    Ok(Value::List(items.clone()))
                }
                Value::Set(items) => {
                    let mut borrowed = items.borrow_mut();
                    if !borrowed.contains(&args[1]) {
                        if borrowed.len() >= max_list_size() { return Err("المجموعة تجاوزت الحد الأقصى".into()); }
                        borrowed.push(args[1].clone());
                    }
                    drop(borrowed);
                    Ok(Value::Set(items.clone()))
                }
                _ => Err("أضف تتطلب قائمة أو مجموعة كمعامل أول".into()),
            }
        }
        "يحتوي" => {
            require_args(name, &args, 2)?;
            match (&args[0], &args[1]) {
                (Value::List(items), sought) => Ok(Value::Bool(items.borrow().contains(sought))),
                (Value::Tuple(items), sought) => Ok(Value::Bool(items.contains(sought))),
                (Value::Set(items), sought) => Ok(Value::Bool(items.borrow().contains(sought))),
                (Value::Text(text), Value::Text(sought)) => Ok(Value::Bool(text.contains(sought))),
                (Value::Map(pairs), Value::Text(key)) => Ok(Value::Bool(pairs.borrow().iter().any(|(k, _)| k == key))),
                _ => Err("يحتوي تتطلب قائمة أو مجموعة أو صفًا أو قاموسًا أو نصين".into()),
            }
        }
        "مفاتيح" => {
            require_args(name, &args, 1)?;
            match &args[0] {
                Value::Map(pairs) => {
                    let keys = pairs.borrow().iter().map(|(key, _)| Value::Text(key.clone())).collect();
                    Ok(Value::list(keys))
                }
                _ => Err("مفاتيح تتطلب قاموسًا".into()),
            }
        }
        "قيم" => {
            require_args(name, &args, 1)?;
            match &args[0] {
                Value::Map(pairs) => {
                    let vals = pairs.borrow().iter().map(|(_, val)| val.clone()).collect();
                    Ok(Value::list(vals))
                }
                _ => Err("قيم تتطلب قاموسًا".into()),
            }
        }
        "احذف" => {
            require_args(name, &args, 2)?;
            match (&args[0], &args[1]) {
                (Value::Map(pairs), Value::Text(key)) => {
                    let mut borrowed = pairs.borrow_mut();
                    borrowed.retain(|(name, _)| name != key);
                    drop(borrowed);
                    Ok(Value::Map(pairs.clone()))
                }
                (Value::List(items), Value::Number(_)) => {
                    let index = checked_index(args[1].clone())?;
                    let mut borrowed = items.borrow_mut();
                    if index >= borrowed.len() { return Err("الفهرس خارج حدود القائمة".into()); }
                    borrowed.remove(index);
                    drop(borrowed);
                    Ok(Value::List(items.clone()))
                }
                (Value::Set(items), val) => {
                    let mut borrowed = items.borrow_mut();
                    borrowed.retain(|item| item != val);
                    drop(borrowed);
                    Ok(Value::Set(items.clone()))
                }
                _ => Err("احذف تتطلب قاموسًا ومفتاحًا نصيًا، أو قائمة وفهرسًا، أو مجموعة وعنصرًا".into()),
            }
        }
        "قسّم" | "قسم" => {
            require_args(name, &args, 2)?;
            match (&args[0], &args[1]) {
                (Value::Text(text), Value::Text(sep)) => {
                    let items: Vec<_> = text.split(sep).map(|v| Value::Text(v.to_owned())).collect();
                    if items.len() > max_list_size() { return Err("القائمة تجاوزت الحد الأقصى".into()); }
                    Ok(Value::list(items))
                }
                _ => Err("قسّم تتطلب نصين".into()),
            }
        }
        "ادمج" => {
            require_args(name, &args, 2)?;
            match (&args[0], &args[1]) {
                (Value::List(items), Value::Text(sep)) => {
                    let borrowed = items.borrow();
                    let strings: Result<Vec<&str>, String> = borrowed.iter().map(|x| match x {
                        Value::Text(v) => Ok(v.as_str()),
                        _ => Err("ادمج تتطلب قائمة من النصوص".into()),
                    }).collect();
                    Ok(Value::Text(strings?.join(sep)))
                }
                (Value::Tuple(items), Value::Text(sep)) => {
                    let strings: Result<Vec<&str>, String> = items.iter().map(|x| match x {
                        Value::Text(v) => Ok(v.as_str()),
                        _ => Err("ادمج تتطلب صفًا من النصوص".into()),
                    }).collect();
                    Ok(Value::Text(strings?.join(sep)))
                }
                _ => Err("ادمج تتطلب قائمة أو صفًا ونصًا للفاصل".into()),
            }
        }
        "استبدل" => {
            require_args(name, &args, 3)?;
            match (&args[0], &args[1], &args[2]) {
                (Value::Text(source), Value::Text(from), Value::Text(to)) => {
                    if from.is_empty() { return Err("لا يجوز أن يكون النص المستبدَل فارغًا".into()); }
                    Ok(Value::Text(source.replace(from, to)))
                }
                _ => Err("استبدل تتطلب ثلاثة نصوص".into()),
            }
        }
        "اقتطع" => {
            require_args(name, &args, 3)?;
            match &args[0] {
                Value::Text(source) => {
                    let first = checked_index(args[1].clone())?;
                    let end = checked_index(args[2].clone())?;
                    let chars: Vec<char> = source.chars().collect();
                    if first > end || end > chars.len() { return Err("حدود الاقتطاع غير صحيحة".into()); }
                    Ok(Value::Text(chars[first..end].iter().collect()))
                }
                _ => Err("اقتطع تتطلب نصًا وفهرسين".into()),
            }
        }
        "نظّف" | "نظف" => {
            require_args(name, &args, 1)?;
            match &args[0] {
                Value::Text(text) => Ok(Value::Text(text.trim().to_string())),
                _ => Err("نظّف تتطلب نصًا".into()),
            }
        }
        "مطلق" | "جذر" | "قرّب" | "قرب" | "جا" | "جتا" | "ظا" | "لوغاريتم" | "لوغ" | "أسي" | "اسي" => {
            require_args(name, &args, 1)?;
            match args[0] {
                Value::Number(num) => {
                    let result = match name {
                        "مطلق" => num.abs(),
                        "جذر" if num >= 0.0 => num.sqrt(),
                        "جذر" => return Err("الجذر التربيعي لعدد سالب غير مدعوم".into()),
                        "جا" => num.sin(),
                        "جتا" => num.cos(),
                        "ظا" => num.tan(),
                        "لوغاريتم" | "لوغ" if num > 0.0 => num.ln(),
                        "لوغاريتم" | "لوغ" => return Err("اللوغاريتم يتطلب عددًا موجبًا أكبر من الصفر".into()),
                        "أسي" | "اسي" => num.exp(),
                        _ => num.round(),
                    };
                    if !result.is_finite() { return Err("الناتج خارج نطاق الأعداد".into()); }
                    Ok(Value::Number(result))
                }
                _ => Err("تتطلب الدالة عددًا".into()),
            }
        }
        "ط" | "قيمة_ط" => {
            if !args.is_empty() { return Err("ط لا تقبل معاملات".into()); }
            Ok(Value::Number(std::f64::consts::PI))
        }
        "هـ" | "قيمة_هـ" => {
            if !args.is_empty() { return Err("هـ لا تقبل معاملات".into()); }
            Ok(Value::Number(std::f64::consts::E))
        }
        "طابع_زمني" => {
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
            Ok(Value::Number(now.as_secs_f64()))
        }
        "نظام_تشغيل" => {
            Ok(Value::Text(std::env::consts::OS.to_string()))
        }
        "خلط" => {
            require_args(name, &args, 1)?;
            match &args[0] {
                Value::List(items) => {
                    let mut borrowed = items.borrow_mut();
                    let len = borrowed.len();
                    if len > 1 {
                        for i in (1..len).rev() {
                            let j = (next_random_u64() as usize) % (i + 1);
                            borrowed.swap(i, j);
                        }
                    }
                    drop(borrowed);
                    Ok(Value::List(items.clone()))
                }
                _ => Err("خلط تتطلب قائمة".into()),
            }
        }
        "عناصر" => {
            require_args(name, &args, 1)?;
            match &args[0] {
                Value::Map(pairs) => {
                    let items: Vec<Value> = pairs.borrow().iter()
                        .map(|(k, v)| Value::Tuple(vec![Value::Text(k.clone()), v.clone()]))
                        .collect();
                    Ok(Value::list(items))
                }
                _ => Err("عناصر تتطلب قاموسًا".into()),
            }
        }
        "افتح" => {
            if args.is_empty() || args.len() > 2 {
                return Err("افتح تتطلب مسار الملف ونمط الفتح اختياريًا".into());
            }
            let path = match &args[0] {
                Value::Text(p) => p.clone(),
                _ => return Err("مسار الملف في افتح يجب أن يكون نصًا".into()),
            };
            let mode = if args.len() == 2 {
                match &args[1] {
                    Value::Text(m) => m.clone(),
                    _ => return Err("نمط الفتح في افتح يجب أن يكون نصًا ('ق'، 'ك'، 'لحق')".into()),
                }
            } else {
                "ق".to_string()
            };
            let fields = vec![
                ("مسار".to_string(), Value::Text(path)),
                ("نمط".to_string(), Value::Text(mode)),
                ("مفتوح".to_string(), Value::Bool(true)),
            ];
            Ok(Value::Instance {
                class_name: "ملف".to_string(),
                fields: std::rc::Rc::new(std::cell::RefCell::new(fields)),
            })
        }
        "أدنى" | "ادنى" | "أعلى" | "اعلى" => {
            require_args(name, &args, 2)?;
            match (&args[0], &args[1]) {
                (Value::Number(a), Value::Number(b)) => Ok(Value::Number(if name == "أدنى" || name == "ادنى" { a.min(*b) } else { a.max(*b) })),
                _ => Err("المقارنة تتطلب رقمين".into()),
            }
        }
        "اقرأ_ملف" => {
            require_args(name, &args, 1)?;
            match &args[0] {
                Value::Text(path) => {
                    let metadata = std::fs::metadata(path).map_err(|e| format!("تعذّرت قراءة الملف: {}", e))?;
                    if metadata.len() > 2_000_000 { return Err("حجم الملف يتجاوز 2 ميغابايت".into()); }
                    std::fs::read_to_string(path).map(Value::Text).map_err(|e| format!("تعذّرت قراءة النص UTF-8: {}", e))
                }
                _ => Err("اقرأ_ملف تتطلب مسارًا نصيًا".into()),
            }
        }
        "اكتب_ملف" => {
            require_args(name, &args, 2)?;
            match (&args[0], &args[1]) {
                (Value::Text(path), Value::Text(contents)) => {
                    if contents.len() > 2_000_000 { return Err("حجم النص يتجاوز 2 ميغابايت".into()); }
                    std::fs::write(path, contents).map_err(|e| format!("تعذّرت كتابة الملف: {}", e))?;
                    Ok(Value::Bool(true))
                }
                _ => Err("اكتب_ملف تتطلب مسارًا ونصًا".into()),
            }
        }
        "مدى" => {
            if !(1..=3).contains(&args.len()) {
                return Err("مدى تتوقع من معامل واحد إلى ثلاثة معاملات".into());
            }
            let (start, end, step) = match args.len() {
                1 => (0.0, expect_integer(&args[0])?, 1.0),
                2 => (expect_integer(&args[0])?, expect_integer(&args[1])?, 1.0),
                _ => (expect_integer(&args[0])?, expect_integer(&args[1])?, expect_integer(&args[2])?),
            };
            if step == 0.0 { return Err("خطوة مدى لا يجوز أن تكون صفرًا".into()); }
            let raw_length = (end - start) / step;
            let length = if raw_length <= 0.0 { 0.0 } else { raw_length.ceil() };
            if !length.is_finite() || length > max_list_size() as f64 {
                return Err("مدى تجاوز الحد الأقصى للقائمة".into());
            }
            let mut out = Vec::with_capacity(length as usize);
            for i in 0..length as usize {
                out.push(Value::Number(start + (i as f64) * step));
            }
            Ok(Value::list(out))
        }
        "عكس" | "اعكس" => {
            require_args(name, &args, 1)?;
            match &args[0] {
                Value::List(items) => {
                    let mut rev = items.borrow().clone();
                    rev.reverse();
                    Ok(Value::list(rev))
                }
                Value::Text(text) => {
                    let rev: String = text.chars().rev().collect();
                    Ok(Value::Text(rev))
                }
                _ => Err("عكس تتطلب قائمة أو نصًا".into()),
            }
        }
        "فرز" => {
            require_args(name, &args, 1)?;
            match &args[0] {
                Value::List(items) => {
                    let mut sorted = items.borrow().clone();
                    if sorted.is_empty() {
                        return Ok(Value::list(sorted));
                    }
                    let all_numbers = sorted.iter().all(|x| matches!(x, Value::Number(_)));
                    let all_strings = sorted.iter().all(|x| matches!(x, Value::Text(_)));
                    if all_numbers {
                        sorted.sort_by(|a, b| match (a, b) {
                            (Value::Number(x), Value::Number(y)) => x.partial_cmp(y).unwrap_or(std::cmp::Ordering::Equal),
                            _ => unreachable!(),
                        });
                        Ok(Value::list(sorted))
                    } else if all_strings {
                        sorted.sort_by(|a, b| match (a, b) {
                            (Value::Text(x), Value::Text(y)) => x.cmp(y),
                            _ => unreachable!(),
                        });
                        Ok(Value::list(sorted))
                    } else {
                        Err("فرز تتطلب قائمة متجانسة من الأرقام أو النصوص".into())
                    }
                }
                _ => Err("فرز تتطلب قائمة".into()),
            }
        }
        "مجموع" => {
            require_args(name, &args, 1)?;
            match &args[0] {
                Value::List(items) => {
                    let mut sum = 0.0;
                    for item in items.borrow().iter() {
                        match item {
                            Value::Number(n) => sum += *n,
                            _ => return Err("مجموع تتطلب قائمة من الأرقام فقط".into()),
                        }
                    }
                    finite_number(sum)
                }
                _ => Err("مجموع تتطلب قائمة".into()),
            }
        }
        "متوسط" => {
            require_args(name, &args, 1)?;
            match &args[0] {
                Value::List(items) => {
                    let borrowed = items.borrow();
                    if borrowed.is_empty() {
                        return Err("لا يمكن حساب متوسط قائمة فارغة".into());
                    }
                    let mut sum = 0.0;
                    for item in borrowed.iter() {
                        match item {
                            Value::Number(n) => sum += *n,
                            _ => return Err("متوسط تتطلب قائمة من الأرقام فقط".into()),
                        }
                    }
                    finite_number(sum / (borrowed.len() as f64))
                }
                _ => Err("متوسط تتطلب قائمة".into()),
            }
        }
        "ابحث" => {
            require_args(name, &args, 2)?;
            match (&args[0], &args[1]) {
                (Value::List(items), target) => {
                    let pos = items.borrow().iter().position(|x| x == target).map(|i| i as f64).unwrap_or(-1.0);
                    Ok(Value::Number(pos))
                }
                (Value::Text(haystack), Value::Text(needle)) => {
                    if let Some(byte_idx) = haystack.find(needle) {
                        let char_idx = haystack[..byte_idx].chars().count() as f64;
                        Ok(Value::Number(char_idx))
                    } else {
                        Ok(Value::Number(-1.0))
                    }
                }
                _ => Err("ابحث تتطلب قائمة وعنصرًا للبحث، أو نصين".into()),
            }
        }
        "يبدأ_ب" | "يبدا_ب" => {
            require_args(name, &args, 2)?;
            match (&args[0], &args[1]) {
                (Value::Text(s), Value::Text(prefix)) => Ok(Value::Bool(s.starts_with(prefix))),
                _ => Err("يبدأ_ب تتطلب نصين".into()),
            }
        }
        "ينتهي_ب" => {
            require_args(name, &args, 2)?;
            match (&args[0], &args[1]) {
                (Value::Text(s), Value::Text(suffix)) => Ok(Value::Bool(s.ends_with(suffix))),
                _ => Err("ينتهي_ب تتطلب نصين".into()),
            }
        }
        "كرر" => {
            require_args(name, &args, 2)?;
            match (&args[0], &args[1]) {
                (Value::Text(s), Value::Number(n)) => {
                    let count = checked_index(Value::Number(*n))?;
                    let total_len = s.len().saturating_mul(count);
                    if total_len > 2_000_000 {
                        return Err("النص المكرر تجاوز الحد الأقصى (2 ميغابايت)".into());
                    }
                    Ok(Value::Text(s.repeat(count)))
                }
                _ => Err("كرر تتطلب نصًا وعددًا صحيحًا موجبًا".into()),
            }
        }
        "أحرف_كبيرة" | "احرف_كبيرة" => {
            require_args(name, &args, 1)?;
            match &args[0] {
                Value::Text(s) => Ok(Value::Text(s.to_uppercase())),
                _ => Err("أحرف_كبيرة تتطلب نصًا".into()),
            }
        }
        "أحرف_صغيرة" | "احرف_صغيرة" => {
            require_args(name, &args, 1)?;
            match &args[0] {
                Value::Text(s) => Ok(Value::Text(s.to_lowercase())),
                _ => Err("أحرف_صغيرة تتطلب نصًا".into()),
            }
        }
        "أرضية" | "ارضية" => {
            require_args(name, &args, 1)?;
            match &args[0] {
                Value::Number(n) => finite_number(n.floor()),
                _ => Err("أرضية تتطلب عددًا".into()),
            }
        }
        "سقف" => {
            require_args(name, &args, 1)?;
            match &args[0] {
                Value::Number(n) => finite_number(n.ceil()),
                _ => Err("سقف تتطلب عددًا".into()),
            }
        }
        "قوة" => {
            require_args(name, &args, 2)?;
            match (&args[0], &args[1]) {
                (Value::Number(base), Value::Number(exp)) => {
                    if *base == 0.0 && *exp < 0.0 {
                        return Err("القسمة على صفر أثناء حساب القوة".into());
                    }
                    let res = base.powf(*exp);
                    finite_number(res)
                }
                _ => Err("قوة تتطلب رقمين (الأساس والأس)".into()),
            }
        }
        "ادخل" => {
            if args.len() > 1 { return Err("ادخل تقبل رسالة اختيارية واحدة".into()); }
            if let Some(Value::Text(prompt)) = args.first() {
                use std::io::Write;
                print!("{}", prompt);
                let _ = std::io::stdout().flush();
            }
            let mut line = String::new();
            std::io::stdin().read_line(&mut line).map_err(|e| format!("تعذّرت قراءة الإدخال: {}", e))?;
            Ok(Value::Text(line.trim_end_matches(['\n', '\r']).to_string()))
        }
        "ملف_موجود" => {
            require_args(name, &args, 1)?;
            match &args[0] {
                Value::Text(path) => Ok(Value::Bool(std::path::Path::new(path).is_file())),
                _ => Err("ملف_موجود تتطلب مسارًا نصيًا".into()),
            }
        }
        "ألحق_ملف" | "الحق_ملف" => {
            require_args(name, &args, 2)?;
            match (&args[0], &args[1]) {
                (Value::Text(path), Value::Text(contents)) => {
                    use std::io::Write;
                    if contents.len() > 2_000_000 { return Err("حجم النص يتجاوز 2 ميغابايت".into()); }
                    let mut file = std::fs::OpenOptions::new().create(true).append(true).open(path)
                        .map_err(|e| format!("تعذّر فتح الملف: {}", e))?;
                    file.write_all(contents.as_bytes()).map_err(|e| format!("تعذّرت الكتابة: {}", e))?;
                    Ok(Value::Bool(true))
                }
                _ => Err("ألحق_ملف تتطلب مسارًا ونصًا".into()),
            }
        }
        "الآن" | "الان" => {
            require_args(name, &args, 0)?;
            let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
                .map_err(|e| format!("خطأ في قراءة الوقت: {}", e))?.as_secs_f64();
            Ok(Value::Number(secs))
        }
        "عدد_صحيح" => {
            require_args(name, &args, 1)?;
            match &args[0] {
                Value::Number(n) => finite_number(n.trunc()),
                Value::Text(s) => finite_number(parse_latin_number(s)?.trunc()),
                _ => Err("عدد_صحيح تقبل رقمًا أو نصًا رقميًا".into()),
            }
        }
        "عشوائي" => {
            require_args(name, &args, 0)?;
            Ok(Value::Number(random_f64()))
        }
        "عدد_عشوائي" => {
            require_args(name, &args, 2)?;
            let min = checked_int(&args[0], "عدد_عشوائي")?;
            let max = checked_int(&args[1], "عدد_عشوائي")?;
            if min > max {
                return Err("الحد الأدنى يجب أن يكون أصغر من أو يساوي الحد الأقصى في عدد_عشوائي".into());
            }
            let range = (max - min + 1) as u64;
            let val = min + (next_random_u64() % range) as i64;
            finite_number(val as f64)
        }
        "عنصر_عشوائي" => {
            require_args(name, &args, 1)?;
            match &args[0] {
                Value::List(items) => {
                    let borrowed = items.borrow();
                    if borrowed.is_empty() {
                        return Err("لا يمكن اختيار عنصر عشوائي من قائمة فارغة".into());
                    }
                    let idx = (next_random_u64() as usize) % borrowed.len();
                    Ok(borrowed[idx].clone())
                }
                _ => Err("عنصر_عشوائي تتطلب قائمة".into()),
            }
        }
        "بيئة" | "بيئه" => {
            require_args(name, &args, 1)?;
            match &args[0] {
                Value::Text(var_name) => match std::env::var(var_name) {
                    Ok(val) => Ok(Value::Text(val)),
                    Err(_) => Ok(Value::Null),
                },
                _ => Err("بيئة تتطلب اسم متغير نصي".into()),
            }
        }
        "وسائط" => {
            require_args(name, &args, 0)?;
            let env_args: Vec<Value> = std::env::args().map(Value::Text).collect();
            Ok(Value::list(env_args))
        }
        "تحليل_json" => {
            require_args(name, &args, 1)?;
            match &args[0] {
                Value::Text(raw) => crate::json::parse_json(raw),
                _ => Err("تحليل_json تتطلب نصًا بتنسيق JSON".into()),
            }
        }
        "ترميز_json" => {
            require_args(name, &args, 1)?;
            let json_str = crate::json::to_json_string(&args[0])?;
            Ok(Value::Text(json_str))
        }
        "تنسيق" => {
            require_args(name, &args, 2)?;
            match (&args[0], &args[1]) {
                (Value::Text(template), Value::List(values)) => {
                    let borrowed = values.borrow();
                    let mut result = String::new();
                    let mut val_idx = 0;
                    let mut chars = template.chars().peekable();
                    while let Some(c) = chars.next() {
                        if c == '{' && chars.peek() == Some(&'}') {
                            chars.next(); // consume '}'
                            if val_idx < borrowed.len() {
                                match &borrowed[val_idx] {
                                    Value::Text(t) => result.push_str(t),
                                    other => result.push_str(&other.to_string()),
                                }
                                val_idx += 1;
                            } else {
                                return Err("عدد القيم في القائمة أقل من علامات التنسيق {}".into());
                            }
                        } else {
                            result.push(c);
                        }
                    }
                    Ok(Value::Text(result))
                }
                _ => Err("تنسيق تتطلب نص قالب وقائمة بالقيم".into()),
            }
        }
        "مجلد_موجود" => {
            require_args(name, &args, 1)?;
            match &args[0] {
                Value::Text(path) => Ok(Value::Bool(std::path::Path::new(path).is_dir())),
                _ => Err("مجلد_موجود تتطلب مساراً نصياً".into()),
            }
        }
        "أنشئ_مجلد" | "انشئ_مجلد" => {
            require_args(name, &args, 1)?;
            match &args[0] {
                Value::Text(path) => {
                    std::fs::create_dir_all(path)
                        .map_err(|e| format!("تعذر إنشاء المجلد '{}': {}", path, e))?;
                    Ok(Value::Bool(true))
                }
                _ => Err("أنشئ_مجلد تتطلب مساراً نصياً".into()),
            }
        }
        "قائمة_ملفات" => {
            require_args(name, &args, 1)?;
            match &args[0] {
                Value::Text(path) => {
                    let entries = std::fs::read_dir(path)
                        .map_err(|e| format!("تعذر قراءة محتويات المجلد '{}': {}", path, e))?;
                    let mut names = Vec::new();
                    for entry in entries {
                        let entry = entry.map_err(|e| format!("خطأ أثناء قراءة مدخل المجلد: {}", e))?;
                        if let Some(name_str) = entry.file_name().to_str() {
                            names.push(name_str.to_string());
                        }
                    }
                    names.sort();
                    Ok(Value::list(names.into_iter().map(Value::Text).collect()))
                }
                _ => Err("قائمة_ملفات تتطلب مساراً نصياً".into()),
            }
        }
        "احذف_ملف" => {
            require_args(name, &args, 1)?;
            match &args[0] {
                Value::Text(path) => {
                    std::fs::remove_file(path)
                        .map_err(|e| format!("تعذر حذف الملف '{}': {}", path, e))?;
                    Ok(Value::Bool(true))
                }
                _ => Err("احذف_ملف تتطلب مساراً نصياً".into()),
            }
        }
        "مسار_حالي" => {
            require_args(name, &args, 0)?;
            let dir = std::env::current_dir()
                .map_err(|e| format!("تعذر معرفة المسار الحالي: {}", e))?;
            Ok(Value::Text(dir.to_string_lossy().into_owned()))
        }
        "اطلب_ويب" | "جلب_ويب" => {
            require_args(name, &args, 1)?;
            match &args[0] {
                Value::Text(url) => http_get(url),
                _ => Err("اطلب_ويب تتطلب رابطاً نصياً (URL)".into()),
            }
        }
        "طلب_وب" | "جلب" => {
            require_args(name, &args, 1)?;
            match &args[0] {
                Value::Text(url) => http_get_full(url),
                _ => Err("طلب_وب تتطلب رابطاً نصياً (URL)".into()),
            }
        }
        "ترميز_قاعدة64" | "قاعدة64" | "base64_encode" => text_b64_encode(args),
        "فك_قاعدة64" | "base64_decode" => text_b64_decode(args),
        "ترميز_url" | "url_encode" => text_url_encode(args),
        "فك_url" | "url_decode" => text_url_decode(args),
        "حشو_يمين" | "حشو_الأيمن" => text_rjust(args),
        "حشو_يسار" | "حشو_الأيسر" => text_ljust(args),
        "أرسل_tcp" | "ارسل_tcp" => tcp_send_builtin(args),
        "خادم_ويب" | "خادم_ويب_بسيط" => web_server_builtin(args),
        // ==================== دوال الرياضيات والإحصاء المتقدمة ====================
        "مضروب" | "عامل" => math_factorial(args),
        "قاسم_مشترك" => math_gcd(args),
        "مضاعف_مشترك" => math_lcm(args),
        "توافيق" => math_comb(args),
        "تباديل" => math_perm(args),
        "لوغاريتم10" | "لوغ10" => math_log10(args),
        "لوغاريتم2" | "لوغ2" => math_log2(args),
        "راديان" => math_radians(args),
        "درجات" => math_degrees(args),
        "تقارب" => math_isclose(args),

        "وسيط" => stats_median(args),
        "منوال" => stats_mode(args),
        "تباين" => stats_variance(args),
        "انحراف_معياري" | "انحراف" => stats_stdev(args),
        "مدى_إحصائي" | "مدى_احصائي" => stats_range(args),
        "متوسط_هندسي" => stats_geometric_mean(args),
        "متوسط_توافقي" => stats_harmonic_mean(args),
        "ارتباط" => stats_correlation(args),
        // ==================== دوال التاريخ والتقويم ====================
        "تاريخ_اليوم" | "اليوم" => Ok(date_today()),
        "فرق_أيام" | "فرق_ايام" => date_diff_days(args),
        "أضف_أيام" | "اضف_ايام" => date_add_days(args),
        "يوم_الأسبوع" | "يوم_الاسبوع" => date_weekday(args),
        // ==================== دوال CSV ====================
        "تحليل_csv" => csv_parse(args),
        "ترميز_csv" => csv_encode(args),
        // ==================== دوال الأردوينو والمتحكمات الدقيقة ====================
        "وضع_المنفذ" | "اكتب_رقمي" | "اقرأ_رقمي" | "اكتب_تماثلي" | "اقرأ_تماثلي"
        | "انتظر_ملي" | "تأخير" | "انتظر_ميكرو" | "وقت_التشغيل" | "نبضة_صوت"
        | "أوقف_صوت" | "تسلسلي_ابدأ" | "تسلسلي_اطبع" | "تسلسلي_متاح"
        | "تسلسلي_اقرأ" | "خريطة_قيمة" | "قيد_قيمة" | "ترجم_أردوينو" | "ترجم_اردوينو"
        | "إعادة_تشغيل" | "اعادة_تشغيل" => {
            eval_arduino_builtin(name, args)
        }
        // ==================== دوال الأيقونات والتصميمات والهواتف والويب ====================
        "أيقونة" | "ايقونة" | "قائمة_الأيقونات" | "قائمة_الايقونات" | "نسق_تصميم"
        | "عنصر_بطاقة" | "عنصر_زر" | "عنصر_إحصائية" | "عنصر_احصائية"
        | "عنصر_مفتاح" | "عنصر_تنبيه" | "عنصر_شارة" | "عنصر_حقل" | "عنصر_شريط_تقدم"
        | "بناء_تطبيق_هاتف" | "تصدير_تطبيق_هاتف" | "بناء_صفحة_ويب"
        | "تصدير_صفحة_ويب" | "تصدير_موقع" => {
            eval_ui_builtin(name, args)
        }
        _ => {
            if crate::stdlib_ext::is_ext_builtin(name) {
                return crate::stdlib_ext::eval_ext_builtin(name, args);
            }
            if crate::web_framework::is_web_builtin(name) {
                return crate::web_framework::eval_web_builtin(name, args);
            }
            if crate::sys_games::is_sys_builtin(name) {
                return crate::sys_games::eval_sys_builtin(name, args);
            }
            if let Some(res) = crate::interop::try_call_interop_builtin(name, &args) {
                return res;
            }
            if crate::async_rt::is_async_builtin(name) {
                return crate::async_rt::eval_async_builtin(name, args);
            }
            if crate::ffi::is_ffi_builtin(name) {
                return crate::ffi::eval_ffi_builtin(name, args);
            }
            if crate::web_modern::is_web_modern_builtin(name) {
                return crate::web_modern::eval_web_modern_builtin(name, args);
            }
            let empty: Vec<&str> = Vec::new();
            Err(crate::diagnostics::suggest_function_error(name, &empty))
        }
    }
}

#[inline(never)]
fn eval_arduino_builtin(name: &str, args: Vec<Value>) -> Result<Value, String> {
    match name {
        "وضع_المنفذ" => {
            require_args(name, &args, 2)?;
            match (&args[0], &args[1]) {
                (Value::Number(_pin), Value::Text(_mode)) => Ok(Value::Bool(true)),
                _ => Err("وضع_المنفذ تتطلب رقم المنفذ ونص الوضع ('مخرج' أو 'مدخل')".into()),
            }
        }
        "اكتب_رقمي" => {
            require_args(name, &args, 2)?;
            match (&args[0], &args[1]) {
                (Value::Number(_pin), Value::Number(v)) => Ok(Value::Number(if *v != 0.0 { 1.0 } else { 0.0 })),
                (Value::Number(_pin), Value::Bool(b)) => Ok(Value::Number(if *b { 1.0 } else { 0.0 })),
                (Value::Number(_pin), Value::Text(s)) => Ok(Value::Number(if s == "عالي" || s == "HIGH" { 1.0 } else { 0.0 })),
                _ => Err("اكتب_رقمي تتطلب رقم المنفذ وحالة المنفذ (1 أو 0 أو 'عالي' أو 'منخفض')".into()),
            }
        }
        "اقرأ_رقمي" => {
            require_args(name, &args, 1)?;
            match &args[0] {
                Value::Number(_) => Ok(Value::Number(0.0)),
                _ => Err("اقرأ_رقمي تتطلب رقم المنفذ".into()),
            }
        }
        "اكتب_تماثلي" => {
            require_args(name, &args, 2)?;
            match (&args[0], &args[1]) {
                (Value::Number(_pin), Value::Number(val)) => Ok(Value::Number(val.clamp(0.0, 255.0))),
                _ => Err("اكتب_تماثلي تتطلب رقم المنفذ وقيمة رقمية (0..255)".into()),
            }
        }
        "اقرأ_تماثلي" => {
            require_args(name, &args, 1)?;
            match &args[0] {
                Value::Number(_) => Ok(Value::Number(512.0)),
                _ => Err("اقرأ_تماثلي تتطلب رقم المنفذ".into()),
            }
        }
        "انتظر_ملي" | "تأخير" => {
            require_args(name, &args, 1)?;
            match &args[0] {
                Value::Number(ms) if *ms >= 0.0 => Ok(Value::Number(*ms)),
                _ => Err("انتظر_ملي تتطلب عدداً موجباً بالملي ثانية".into()),
            }
        }
        "انتظر_ميكرو" => {
            require_args(name, &args, 1)?;
            match &args[0] {
                Value::Number(us) if *us >= 0.0 => Ok(Value::Number(*us)),
                _ => Err("انتظر_ميكرو تتطلب عدداً موجباً بالميكرو ثانية".into()),
            }
        }
        "وقت_التشغيل" => {
            require_args(name, &args, 0)?;
            Ok(Value::Number(1000.0))
        }
        "نبضة_صوت" => {
            if args.len() != 2 && args.len() != 3 {
                return Err("نبضة_صوت تتطلب منفذاً وتردداً (ومدة اختيارية)".into());
            }
            Ok(Value::Bool(true))
        }
        "أوقف_صوت" => {
            require_args(name, &args, 1)?;
            Ok(Value::Bool(true))
        }
        "تسلسلي_ابدأ" => {
            require_args(name, &args, 1)?;
            Ok(Value::Bool(true))
        }
        "تسلسلي_اطبع" => {
            require_args(name, &args, 1)?;
            Ok(Value::Text(args[0].to_string()))
        }
        "تسلسلي_متاح" => {
            require_args(name, &args, 0)?;
            Ok(Value::Bool(false))
        }
        "تسلسلي_اقرأ" => {
            require_args(name, &args, 0)?;
            Ok(Value::Text(String::new()))
        }
        "خريطة_قيمة" => {
            require_args(name, &args, 5)?;
            match (&args[0], &args[1], &args[2], &args[3], &args[4]) {
                (
                    Value::Number(x),
                    Value::Number(in_min),
                    Value::Number(in_max),
                    Value::Number(out_min),
                    Value::Number(out_max),
                ) => {
                    if (in_max - in_min).abs() < f64::EPSILON {
                        return Err("نطاق الإدخال في خريطة_قيمة لا يمكن أن يكون صفراً".into());
                    }
                    let mapped = (x - in_min) * (out_max - out_min) / (in_max - in_min) + out_min;
                    Ok(Value::Number(mapped))
                }
                _ => Err("خريطة_قيمة تتطلب 5 أرقام: (القيمة، أدنى_إدخال، أقصى_إدخال، أدنى_إخراج، أقصى_إخراج)".into()),
            }
        }
        "قيد_قيمة" => {
            require_args(name, &args, 3)?;
            match (&args[0], &args[1], &args[2]) {
                (Value::Number(x), Value::Number(low), Value::Number(high)) => {
                    Ok(Value::Number(x.clamp(*low, *high)))
                }
                _ => Err("قيد_قيمة تتطلب 3 أرقام: (القيمة، الحد_الأدنى، الحد_الأعلى)".into()),
            }
        }
        "ترجم_أردوينو" | "ترجم_اردوينو" => {
            require_args(name, &args, 1)?;
            match &args[0] {
                Value::Text(src) => {
                    let ino = crate::arduino::transpile_arduino(src)?;
                    Ok(Value::Text(ino))
                }
                _ => Err("ترجم_أردوينو تتطلب نص شيفرة لسان".into()),
            }
        }
        "إعادة_تشغيل" | "اعادة_تشغيل" => {
            Ok(Value::Bool(true))
        }
        _ => unreachable!(),
    }
}

#[inline(never)]
fn eval_ui_builtin(name: &str, args: Vec<Value>) -> Result<Value, String> {
    match name {
        "أيقونة" | "ايقونة" => {
            if args.is_empty() || args.len() > 3 {
                return Err("أيقونة تتطلب اسم الأيقونة (وحجمًا ولونًا اختياريين)".into());
            }
            let icon_name = match &args[0] {
                Value::Text(s) => s.as_str(),
                _ => return Err("اسم الأيقونة يجب أن يكون نصاً".into()),
            };
            let size = if args.len() >= 2 {
                match &args[1] {
                    Value::Number(n) if *n > 0.0 => *n as u32,
                    _ => 24,
                }
            } else {
                24
            };
            let color = if args.len() == 3 {
                match &args[2] {
                    Value::Text(c) => c.as_str(),
                    _ => "currentColor",
                }
            } else {
                "currentColor"
            };
            Ok(Value::Text(crate::ui::get_icon_svg(icon_name, size, color)))
        }
        "قائمة_الأيقونات" | "قائمة_الايقونات" => {
            require_args(name, &args, 0)?;
            let list = crate::ui::ICON_NAMES
                .iter()
                .map(|s| Value::Text((*s).to_string()))
                .collect();
            Ok(Value::list(list))
        }
        "نسق_تصميم" => {
            require_args(name, &args, 1)?;
            match &args[0] {
                Value::Text(theme) => Ok(Value::Text(crate::ui::get_theme_css(theme).to_string())),
                _ => Err("نسق_تصميم تتطلب اسم النسق نصاً (مثل 'داكن'، 'فاتح'، 'زمردي'، 'ملكي')".into()),
            }
        }
        "عنصر_بطاقة" => {
            if args.len() < 2 || args.len() > 3 {
                return Err("عنصر_بطاقة تتطلب (عنوان، وصف، [أيقونة])".into());
            }
            let title = args[0].to_string();
            let desc = args[1].to_string();
            let icon_name = if args.len() == 3 { args[2].to_string() } else { "نجمة".into() };
            let svg = crate::ui::get_icon_svg(&icon_name, 22, "currentColor");
            let html = format!(
                r#"<div class="lsn-card"><div class="lsn-card-icon">{svg}</div><div class="lsn-card-body"><h3>{title}</h3><p>{desc}</p></div></div>"#
            );
            Ok(Value::Text(html))
        }
        "عنصر_زر" => {
            if args.is_empty() || args.len() > 3 {
                return Err("عنصر_زر تتطلب (نص_الزر، [أيقونة]، [رسالة])".into());
            }
            let label = args[0].to_string();
            let icon_name = if args.len() >= 2 { args[1].to_string() } else { "تشغيل".into() };
            let msg = if args.len() == 3 { args[2].to_string() } else { label.clone() };
            let svg = crate::ui::get_icon_svg(&icon_name, 18, "#ffffff");
            let html = format!(
                r#"<button class="lsn-btn" onclick="if(window.showToast)showToast('{msg}')">{svg}<span>{label}</span></button>"#
            );
            Ok(Value::Text(html))
        }
        "عنصر_إحصائية" | "عنصر_احصائية" => {
            if args.len() < 2 || args.len() > 3 {
                return Err("عنصر_إحصائية تتطلب (عنوان، قيمة، [أيقونة])".into());
            }
            let title = args[0].to_string();
            let val = args[1].to_string();
            let icon_name = if args.len() == 3 { args[2].to_string() } else { "حرارة".into() };
            let svg = crate::ui::get_icon_svg(&icon_name, 18, "currentColor");
            let html = format!(
                r#"<div class="lsn-stat"><div class="lsn-stat-top"><span>{title}</span>{svg}</div><div class="lsn-stat-val">{val}</div></div>"#
            );
            Ok(Value::Text(html))
        }
        "عنصر_مفتاح" => {
            if args.len() < 2 || args.len() > 3 {
                return Err("عنصر_مفتاح تتطلب (عنوان، أيقونة، [مفعّل])".into());
            }
            let title = args[0].to_string();
            let icon_name = args[1].to_string();
            let is_on = if args.len() == 3 {
                matches!(args[2], Value::Bool(true) | Value::Number(1.0))
            } else {
                true
            };
            let on_cls = if is_on { "on" } else { "" };
            let svg = crate::ui::get_icon_svg(&icon_name, 20, "var(--primary)");
            let html = format!(
                r#"<div class="lsn-switch-row"><div class="lsn-switch-label">{svg}<span>{title}</span></div><button class="lsn-toggle {on_cls}" onclick="toggleSwitch(this, '{title}')"></button></div>"#
            );
            Ok(Value::Text(html))
        }
        "عنصر_تنبيه" => {
            require_args(name, &args, 2)?;
            let text = args[0].to_string();
            let kind = args[1].to_string();
            let svg = crate::ui::get_icon_svg(&kind, 20, "currentColor");
            let html = format!(
                r#"<div class="lsn-card" style="border-color:var(--primary)"><div class="lsn-card-icon">{svg}</div><div class="lsn-card-body"><p>{text}</p></div></div>"#
            );
            Ok(Value::Text(html))
        }
        "عنصر_شارة" => {
            require_args(name, &args, 1)?;
            let text = args[0].to_string();
            let html = format!(
                r#"<span style="display:inline-block;padding:4px 10px;border-radius:999px;background:var(--surface-2);color:var(--primary);font-size:12px;font-weight:700">{text}</span>"#
            );
            Ok(Value::Text(html))
        }
        "عنصر_حقل" => {
            require_args(name, &args, 2)?;
            let label = args[0].to_string();
            let placeholder = args[1].to_string();
            let html = format!(
                r#"<div style="display:flex;flex-direction:column;gap:6px"><label style="font-size:13px;color:var(--muted)">{label}</label><input placeholder="{placeholder}" style="padding:11px 14px;border-radius:12px;border:1px solid var(--border);background:var(--surface);color:var(--text)"/></div>"#
            );
            Ok(Value::Text(html))
        }
        "عنصر_شريط_تقدم" => {
            require_args(name, &args, 2)?;
            let label = args[0].to_string();
            let pct = match &args[1] {
                Value::Number(n) => n.clamp(0.0, 100.0),
                _ => 50.0,
            };
            let html = format!(
                r#"<div class="lsn-card" style="flex-direction:column;align-items:stretch;gap:8px"><div style="display:flex;justify-content:space-between;font-size:13px"><span>{label}</span><span>{pct}%</span></div><div style="height:8px;background:var(--surface-2);border-radius:4px;overflow:hidden"><div style="width:{pct}%;height:100%;background:var(--primary)"></div></div></div>"#
            );
            Ok(Value::Text(html))
        }
        "بناء_تطبيق_هاتف" => {
            if args.len() < 3 || args.len() > 4 {
                return Err("بناء_تطبيق_هاتف تتطلب (اسم_التطبيق، النسق، الأيقونة، [قائمة_العناصر])".into());
            }
            let app_name = args[0].to_string();
            let theme = args[1].to_string();
            let icon = args[2].to_string();
            let mut items = Vec::new();
            if args.len() == 4 {
                if let Value::List(list) = &args[3] {
                    for item in list.borrow().iter() {
                        items.push(item.to_string());
                    }
                }
            }
            let html = crate::ui::build_mobile_app_html(&app_name, &theme, &icon, &items, &[]);
            Ok(Value::Text(html))
        }
        "تصدير_تطبيق_هاتف" => {
            require_args(name, &args, 3)?;
            let app_name = args[0].to_string();
            let html = args[1].to_string();
            let out_dir = args[2].to_string();
            let path = crate::ui::export_mobile_pwa(&app_name, &html, std::path::Path::new(&out_dir))?;
            Ok(Value::Text(path.to_string_lossy().into_owned()))
        }
        "بناء_صفحة_ويب" => {
            require_args(name, &args, 3)?;
            let title = args[0].to_string();
            let theme = args[1].to_string();
            let mut sections = Vec::new();
            if let Value::List(list) = &args[2] {
                for item in list.borrow().iter() {
                    sections.push(item.to_string());
                }
            }
            Ok(Value::Text(crate::ui::build_web_page_html(&title, &theme, &sections)))
        }
        "تصدير_صفحة_ويب" | "تصدير_موقع" => {
            require_args(name, &args, 3)?;
            let site_name = args[0].to_string();
            let html = args[1].to_string();
            let out_dir = args[2].to_string();
            let path = crate::ui::export_web_page(&site_name, &html, std::path::Path::new(&out_dir))?;
            Ok(Value::Text(path.to_string_lossy().into_owned()))
        }
        _ => unreachable!(),
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn http_get(url: &str) -> Result<Value, String> {
    use std::io::{Read, Write};
    use std::net::TcpStream;

    let stripped = if let Some(s) = url.strip_prefix("http://") {
        s
    } else if url.starts_with("https://") {
        return Err("اطلب_ويب المدمجة بدون مكتبات خارجية تدعم بروتوكول http:// المباشر؛ لبروتوكول https استخدم خادم وكيل محلي".into());
    } else {
        url
    };

    let (host_port, path) = match stripped.find('/') {
        Some(idx) => (&stripped[..idx], &stripped[idx..]),
        None => (stripped, "/"),
    };

    let addr = if host_port.contains(':') {
        host_port.to_string()
    } else {
        format!("{}:80", host_port)
    };

    let host_only = host_port.split(':').next().unwrap_or(host_port);

    let mut stream = TcpStream::connect(&addr)
        .map_err(|e| format!("تعذر الاتصال بالخادم '{}': {}", addr, e))?;
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(10)));

    let request = format!(
        "GET {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: Lisan/1.0\r\nConnection: close\r\n\r\n",
        path, host_only
    );
    stream.write_all(request.as_bytes())
        .map_err(|e| format!("فشل إرسال طلب الشبكة: {}", e))?;

    let mut response = Vec::new();
    stream.read_to_end(&mut response)
        .map_err(|e| format!("فشل قراءة استجابة الشبكة: {}", e))?;

    let text = String::from_utf8_lossy(&response);
    if let Some(idx) = text.find("\r\n\r\n") {
        Ok(Value::Text(text[idx + 4..].to_string()))
    } else if let Some(idx) = text.find("\n\n") {
        Ok(Value::Text(text[idx + 2..].to_string()))
    } else {
        Ok(Value::Text(text.into_owned()))
    }
}

#[cfg(target_arch = "wasm32")]
fn http_get(_url: &str) -> Result<Value, String> {
    Err("اطلب_ويب عبر المقابس المباشرة غير متاحة داخل WebAssembly".into())
}

#[cfg(not(target_arch = "wasm32"))]
fn http_get_full(url: &str) -> Result<Value, String> {
    use std::io::{Read, Write};
    use std::net::TcpStream;

    let stripped = if let Some(s) = url.strip_prefix("http://") {
        s
    } else if url.starts_with("https://") {
        return Err("طلب_وب المدمجة بدون مكتبات خارجية تدعم بروتوكول http:// المباشر؛ لبروتوكول https استخدم خادم وكيل محلي".into());
    } else {
        url
    };

    let (host_port, path) = match stripped.find('/') {
        Some(idx) => (&stripped[..idx], &stripped[idx..]),
        None => (stripped, "/"),
    };

    let addr = if host_port.contains(':') {
        host_port.to_string()
    } else {
        format!("{}:80", host_port)
    };

    let host_only = host_port.split(':').next().unwrap_or(host_port);

    let mut stream = TcpStream::connect(&addr)
        .map_err(|e| format!("تعذر الاتصال بالخادم '{}': {}", addr, e))?;
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(10)));

    let request = format!(
        "GET {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: Lisan/1.0\r\nConnection: close\r\n\r\n",
        path, host_only
    );
    stream.write_all(request.as_bytes())
        .map_err(|e| format!("فشل إرسال طلب الشبكة: {}", e))?;

    let mut response = Vec::new();
    stream.read_to_end(&mut response)
        .map_err(|e| format!("فشل قراءة استجابة الشبكة: {}", e))?;

    let text = String::from_utf8_lossy(&response);
    let (header_part, body_part) = if let Some(idx) = text.find("\r\n\r\n") {
        (&text[..idx], &text[idx + 4..])
    } else if let Some(idx) = text.find("\n\n") {
        (&text[..idx], &text[idx + 2..])
    } else {
        ("", text.as_ref())
    };

    let mut status_code = 200.0;
    if let Some(first_line) = header_part.lines().next() {
        let pieces: Vec<&str> = first_line.split_whitespace().collect();
        if pieces.len() >= 2 {
            if let Ok(code) = pieces[1].parse::<f64>() {
                status_code = code;
            }
        }
    }

    let success = status_code >= 200.0 && status_code < 400.0;
    let mut map_fields = Vec::new();
    map_fields.push(("حالة".to_string(), Value::Number(status_code)));
    map_fields.push(("نص".to_string(), Value::Text(body_part.to_string())));
    map_fields.push(("نجاح".to_string(), Value::Bool(success)));
    Ok(Value::map(map_fields))
}

#[cfg(target_arch = "wasm32")]
fn http_get_full(_url: &str) -> Result<Value, String> {
    Err("طلب_وب عبر المقابس المباشرة غير متاحة داخل WebAssembly".into())
}

#[cfg(not(target_arch = "wasm32"))]
fn tcp_send_builtin(args: Vec<Value>) -> Result<Value, String> {
    if args.len() < 3 {
        return Err("أرسل_tcp تتطلب 3 معاملات: (مضيف, منفذ, رسالة)".into());
    }
    let host = match &args[0] {
        Value::Text(s) => s.as_str(),
        _ => return Err("المضيف يجب أن يكون نصاً".into()),
    };
    let port = match &args[1] {
        Value::Number(n) if *n > 0.0 && *n <= 65535.0 => *n as u16,
        _ => return Err("المنفذ يجب أن يكون عدداً صحيحاً بين 1 و 65535".into()),
    };
    let message = match &args[2] {
        Value::Text(s) => s.as_str(),
        other => &other.to_string(),
    };

    use std::io::{Read, Write};
    use std::net::TcpStream;
    use std::time::Duration;

    let mut stream = TcpStream::connect((host, port))
        .map_err(|e| format!("فشل الاتصال بـ '{}:{}': {}", host, port, e))?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));
    stream.write_all(message.as_bytes())
        .map_err(|e| format!("فشل إرسال البيانات: {}", e))?;
    let _ = stream.shutdown(std::net::Shutdown::Write);
    let mut response = Vec::new();
    let _ = stream.read_to_end(&mut response);
    Ok(Value::Text(String::from_utf8_lossy(&response).into_owned()))
}

#[cfg(target_arch = "wasm32")]
fn tcp_send_builtin(_args: Vec<Value>) -> Result<Value, String> {
    Err("ميزة TCP غير مدعومة في بيئة WebAssembly".into())
}

#[cfg(not(target_arch = "wasm32"))]
fn web_server_builtin(args: Vec<Value>) -> Result<Value, String> {
    if args.is_empty() {
        return Err("خادم_ويب يتطلب على الأقل رقم المنفذ".into());
    }
    let port = match &args[0] {
        Value::Number(n) if *n > 0.0 && *n <= 65535.0 => *n as u16,
        _ => return Err("المنفذ يجب أن يكون عدداً صحيحاً بين 1 و 65535".into()),
    };
    let routes = if args.len() > 1 {
        match &args[1] {
            Value::Map(m) => m.borrow().clone(),
            _ => return Err("المسارات يجب أن تكون قاموساً يربط المسار بمحتوى الرد".into()),
        }
    } else {
        vec![("/".to_string(), Value::Text("خادم لسان يعمل بنجاح".to_string()))]
    };

    let req_limit = if args.len() > 2 {
        match &args[2] {
            Value::Number(n) => *n as i64,
            _ => 0,
        }
    } else {
        0
    };

    use std::io::{Read, Write};
    use std::net::TcpListener;

    let listener = TcpListener::bind(("127.0.0.1", port))
        .map_err(|e| format!("فشل تشغيل خادم الويب على المنفذ {}: {}", port, e))?;

    let mut handled = 0;
    while req_limit <= 0 || handled < req_limit {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut buf = [0u8; 4096];
            let bytes_read = stream.read(&mut buf).unwrap_or(0);
            if bytes_read == 0 {
                continue;
            }
            let req = String::from_utf8_lossy(&buf[..bytes_read]);
            let path = req.lines().next()
                .and_then(|l| l.split_whitespace().nth(1))
                .unwrap_or("/");

            let body = routes.iter()
                .find(|(k, _)| k == path || (k == "/" && path.is_empty()))
                .map(|(_, v)| v.to_string())
                .unwrap_or_else(|| {
                    if routes.len() == 1 {
                        routes[0].1.to_string()
                    } else {
                        "<h1>404 الصفحة غير موجودة في خادم لسان</h1>".to_string()
                    }
                });

            let trimmed = body.trim_start();
            let content_type = if trimmed.starts_with('<') || trimmed.to_lowercase().starts_with("<!doctype") {
                "text/html; charset=utf-8"
            } else if trimmed.starts_with('{') || trimmed.starts_with('[') {
                "application/json; charset=utf-8"
            } else {
                "text/plain; charset=utf-8"
            };

            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                content_type,
                body.as_bytes().len(),
                body
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
            handled += 1;
        }
    }

    Ok(Value::Bool(true))
}

#[cfg(target_arch = "wasm32")]
fn web_server_builtin(_args: Vec<Value>) -> Result<Value, String> {
    Err("خادم الويب غير مدعوم في بيئة WebAssembly".into())
}

fn base64_encode_str(text: &str) -> String {
    const CHARSET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let bytes = text.as_bytes();
    let mut result = String::with_capacity((bytes.len() + 2) / 3 * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0];
        let b1 = if chunk.len() > 1 { chunk[1] } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] } else { 0 };

        result.push(CHARSET[(b0 >> 2) as usize] as char);
        result.push(CHARSET[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
        if chunk.len() > 1 {
            result.push(CHARSET[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize] as char);
        } else {
            result.push('=');
        }
        if chunk.len() > 2 {
            result.push(CHARSET[(b2 & 0x3f) as usize] as char);
        } else {
            result.push('=');
        }
    }
    result
}

fn base64_decode_str(s: &str) -> Result<String, String> {
    fn decode_char(c: u8) -> Option<u8> {
        match c {
            b'A'..=b'Z' => Some(c - b'A'),
            b'a'..=b'z' => Some(c - b'a' + 26),
            b'0'..=b'9' => Some(c - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let filtered: Vec<u8> = s.bytes().filter(|&b| !b.is_ascii_whitespace()).collect();
    if filtered.len() % 4 != 0 {
        return Err("نص قاعدة64 غير صالح: الطول غير متوافق مع متطلبات التشفير".into());
    }
    let mut out = Vec::with_capacity(filtered.len() * 3 / 4);
    for chunk in filtered.chunks(4) {
        let c0 = decode_char(chunk[0]).ok_or("محرف غير صالح في قاعدة64")?;
        let c1 = decode_char(chunk[1]).ok_or("محرف غير صالح في قاعدة64")?;
        out.push((c0 << 2) | (c1 >> 4));
        if chunk[2] != b'=' {
            let c2 = decode_char(chunk[2]).ok_or("محرف غير صالح في قاعدة64")?;
            out.push(((c1 & 0x0f) << 4) | (c2 >> 2));
            if chunk[3] != b'=' {
                let c3 = decode_char(chunk[3]).ok_or("محرف غير صالح في قاعدة64")?;
                out.push(((c2 & 0x03) << 6) | c3);
            }
        }
    }
    String::from_utf8(out).map_err(|e| format!("فشل تحويل البيانات المسترجعة إلى نص UTF-8 سليم: {}", e))
}

fn url_encode_str(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.' || b == b'~' {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

fn url_decode_str(s: &str) -> Result<String, String> {
    let mut bytes = Vec::new();
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '%' && i + 2 < chars.len() {
            let hex: String = chars[i+1..=i+2].iter().collect();
            if let Ok(b) = u8::from_str_radix(&hex, 16) {
                bytes.push(b);
                i += 3;
                continue;
            }
        } else if chars[i] == '+' {
            bytes.push(b' ');
            i += 1;
            continue;
        }
        let mut buf = [0u8; 4];
        let encoded = chars[i].encode_utf8(&mut buf);
        bytes.extend_from_slice(encoded.as_bytes());
        i += 1;
    }
    String::from_utf8(bytes).map_err(|e| format!("فشل فك ترميز الرابط: {}", e))
}

fn text_b64_encode(args: Vec<Value>) -> Result<Value, String> {
    if args.is_empty() {
        return Err("ترميز_قاعدة64 تتطلب نصاً للترميز".into());
    }
    match &args[0] {
        Value::Text(s) => Ok(Value::Text(base64_encode_str(s))),
        other => Ok(Value::Text(base64_encode_str(&other.to_string()))),
    }
}

fn text_b64_decode(args: Vec<Value>) -> Result<Value, String> {
    if args.is_empty() {
        return Err("فك_قاعدة64 تتطلب نصاً مفكوكاً".into());
    }
    match &args[0] {
        Value::Text(s) => {
            let decoded = base64_decode_str(s)?;
            Ok(Value::Text(decoded))
        }
        _ => Err("فك_قاعدة64 تتطلب نصاً".into()),
    }
}

fn text_url_encode(args: Vec<Value>) -> Result<Value, String> {
    if args.is_empty() {
        return Err("ترميز_url تتطلب نصاً".into());
    }
    match &args[0] {
        Value::Text(s) => Ok(Value::Text(url_encode_str(s))),
        other => Ok(Value::Text(url_encode_str(&other.to_string()))),
    }
}

fn text_url_decode(args: Vec<Value>) -> Result<Value, String> {
    if args.is_empty() {
        return Err("فك_url تتطلب نصاً مرمزاً".into());
    }
    match &args[0] {
        Value::Text(s) => {
            let decoded = url_decode_str(s)?;
            Ok(Value::Text(decoded))
        }
        _ => Err("فك_url تتطلب نصاً".into()),
    }
}

fn text_rjust(args: Vec<Value>) -> Result<Value, String> {
    if args.len() < 2 {
        return Err("حشو_يمين تتطلب (نص، الطول_المستهدف)".into());
    }
    let text = match &args[0] {
        Value::Text(s) => s.clone(),
        other => other.to_string(),
    };
    let target_len = match &args[1] {
        Value::Number(n) if *n >= 0.0 => *n as usize,
        _ => return Err("الطول المستهدف يجب أن يكون عدداً صحيحاً موجباً".into()),
    };
    let pad_char = if args.len() > 2 {
        match &args[2] {
            Value::Text(s) => s.chars().next().unwrap_or(' '),
            _ => ' ',
        }
    } else {
        ' '
    };
    let current_len = text.chars().count();
    if current_len >= target_len {
        Ok(Value::Text(text))
    } else {
        let pad_count = target_len - current_len;
        let padding: String = std::iter::repeat(pad_char).take(pad_count).collect();
        Ok(Value::Text(format!("{}{}", padding, text)))
    }
}

fn text_ljust(args: Vec<Value>) -> Result<Value, String> {
    if args.len() < 2 {
        return Err("حشو_يسار تتطلب (نص، الطول_المستهدف)".into());
    }
    let text = match &args[0] {
        Value::Text(s) => s.clone(),
        other => other.to_string(),
    };
    let target_len = match &args[1] {
        Value::Number(n) if *n >= 0.0 => *n as usize,
        _ => return Err("الطول المستهدف يجب أن يكون عدداً صحيحاً موجباً".into()),
    };
    let pad_char = if args.len() > 2 {
        match &args[2] {
            Value::Text(s) => s.chars().next().unwrap_or(' '),
            _ => ' ',
        }
    } else {
        ' '
    };
    let current_len = text.chars().count();
    if current_len >= target_len {
        Ok(Value::Text(text))
    } else {
        let pad_count = target_len - current_len;
        let padding: String = std::iter::repeat(pad_char).take(pad_count).collect();
        Ok(Value::Text(format!("{}{}", text, padding)))
    }
}

pub(crate) fn call_builtin_for_module(name: &str, method_name: &str, evaluated_args: Vec<Value>) -> Result<Value, String> {
    let norm = crate::diagnostics::normalize_arabic(name);
    match norm.as_str() {
        "رياضيات" | "math" => {
            let m = crate::diagnostics::normalize_arabic(method_name);
            match m.as_str() {
                "جذر" | "مطلق" | "قرب" | "قرّب" | "ارضية" | "أرضية" | "سقف" | "قوة"
                | "اعلى" | "أعلى" | "ادنى" | "أدنى" | "مجموع" | "متوسط"
                | "جا" | "جتا" | "ظا" | "لوغاريتم" | "لوغ" | "اسي" | "أسي"
                | "مضروب" | "عامل" | "قاسم_مشترك" | "مضاعف_مشترك" | "توافيق" | "تباديل"
                | "لوغاريتم10" | "لوغ10" | "لوغاريتم2" | "لوغ2"
                | "راديان" | "درجات" | "تقارب" => {
                    call_builtin(method_name, evaluated_args)
                }
                _ => Err(format!("الدالة الرياضية '{}' غير معروفة في وحدة الرياضيات", method_name)),
            }
        }
        "إحصاء" | "احصاء" | "stats" | "statistics" => {
            let m = crate::diagnostics::normalize_arabic(method_name);
            match m.as_str() {
                "متوسط" | "mean" => call_builtin("متوسط", evaluated_args),
                "وسيط" | "median" => stats_median(evaluated_args),
                "منوال" | "mode" => stats_mode(evaluated_args),
                "تباين" | "variance" => stats_variance(evaluated_args),
                "انحراف_معياري" | "انحراف" | "stdev" => stats_stdev(evaluated_args),
                "مدي" | "مدى" | "مدي_احصائي" | "مدى_إحصائي" | "مدي_إحصائي" | "مدى_احصائي" | "range" => stats_range(evaluated_args),
                "متوسط_هندسي" | "geometric_mean" => stats_geometric_mean(evaluated_args),
                "متوسط_توافقي" | "harmonic_mean" => stats_harmonic_mean(evaluated_args),
                "ارتباط" | "correlation" => stats_correlation(evaluated_args),
                _ => Err(format!("الدالة الإحصائية '{}' غير معروفة في وحدة الإحصاء", method_name)),
            }
        }
        "ملفات" | "io" | "fs" => {
            match method_name {
                "اقرأ_ملف" | "اكتب_ملف" | "ألحق_ملف" | "الحق_ملف"
                | "ملف_موجود" | "مجلد_موجود" | "أنشئ_مجلد" | "انشئ_مجلد"
                | "احذف_ملف" | "قائمة_ملفات" | "افتح" => {
                    call_builtin(method_name, evaluated_args)
                }
                _ => Err(format!("الدالة '{}' غير معروفة في وحدة الملفات", method_name)),
            }
        }
        "نظام" | "sys" | "os" => {
            match method_name {
                "بيئة" | "وسائط" | "مسار_حالي" | "نظام_تشغيل" | "خروج" => {
                    call_builtin(method_name, evaluated_args)
                }
                _ => Err(format!("الدالة '{}' غير معروفة في وحدة النظام", method_name)),
            }
        }
        "وقت" | "time" => {
            match method_name {
                "الآن" | "الان" | "طابع_زمني" | "انتظر_ملي" | "تأخير" | "انتظر_ميكرو" | "وقت_التشغيل" => {
                    call_builtin(method_name, evaluated_args)
                }
                _ => Err(format!("الدالة '{}' غير معروفة في وحدة الوقت", method_name)),
            }
        }
        "عشوائي" | "random" => {
            match method_name {
                "عشوائي" | "عدد_عشوائي" | "عنصر_عشوائي" | "خلط" => {
                    call_builtin(method_name, evaluated_args)
                }
                _ => Err(format!("الدالة '{}' غير معروفة في وحدة العشوائي", method_name)),
            }
        }
        "جيسون" | "json" => {
            match method_name {
                "تحليل" | "تحليل_json" => call_builtin("تحليل_json", evaluated_args),
                "ترميز" | "ترميز_json" => call_builtin("ترميز_json", evaluated_args),
                _ => Err(format!("الدالة '{}' غير معروفة في وحدة جيسون", method_name)),
            }
        }
        "شبكة" | "شبكه" | "شبكات" | "net" | "network" | "http" => {
            let m = crate::diagnostics::normalize_arabic(method_name);
            match m.as_str() {
                "طلب_وب" | "جلب" | "اطلب_ويب" | "جلب_ويب" | "get" => {
                    if evaluated_args.is_empty() {
                        return Err("طلب_وب تتطلب رابطاً نصياً".into());
                    }
                    match &evaluated_args[0] {
                        Value::Text(u) => http_get_full(u),
                        _ => Err("طلب_وب تتطلب رابطاً نصياً".into()),
                    }
                }
                "أرسل_tcp" | "ارسل_tcp" | "send_tcp" => {
                    tcp_send_builtin(evaluated_args)
                }
                "خادم_ويب" | "خادم_ويب_بسيط" | "web_server" => {
                    web_server_builtin(evaluated_args)
                }
                _ => Err(format!("الدالة '{}' غير معروفة في وحدة الشبكة", method_name)),
            }
        }
        "نصوص" | "نص" | "text" | "string" | "strings" => {
            let m = crate::diagnostics::normalize_arabic(method_name);
            match m.as_str() {
                "ترميز_قاعده64" | "ترميز_قاعدة64" | "قاعده64" | "قاعدة64" | "base64_encode" => text_b64_encode(evaluated_args),
                "فك_قاعده64" | "فك_قاعدة64" | "base64_decode" => text_b64_decode(evaluated_args),
                "ترميز_url" | "url_encode" => text_url_encode(evaluated_args),
                "فك_url" | "url_decode" => text_url_decode(evaluated_args),
                "حشو_يمين" | "حشو_الايمن" | "حشو_الأيمن" | "rjust" => text_rjust(evaluated_args),
                "حشو_يسار" | "حشو_الايسر" | "حشو_الأيسر" | "ljust" => text_ljust(evaluated_args),
                "تكرار" | "كرر" | "repeat" => call_builtin("كرر", evaluated_args),
                "يبدأ_ب" | "يبدا_ب" | "startswith" => call_builtin("يبدأ_ب", evaluated_args),
                "ينتهي_ب" | "endswith" => call_builtin("ينتهي_ب", evaluated_args),
                "تقسيم" | "قسّم" | "قسم" | "split" => call_builtin("قسّم", evaluated_args),
                "استبدل" | "replace" => call_builtin("استبدل", evaluated_args),
                _ => Err(format!("الدالة '{}' غير معروفة في وحدة النصوص", method_name)),
            }
        }
        "تاريخ" | "date" | "datetime" => {
            let m = crate::diagnostics::normalize_arabic(method_name);
            match m.as_str() {
                "تاريخ_اليوم" | "اليوم" | "today" => Ok(date_today()),
                "الان" | "الآن" | "now" => Ok(date_now()),
                "طابع_زمني" | "timestamp" => call_builtin("طابع_زمني", evaluated_args),
                "سنة" | "عام" | "year" => date_get_component("سنة", evaluated_args),
                "شهر" | "month" => date_get_component("شهر", evaluated_args),
                "يوم" | "day" => date_get_component("يوم", evaluated_args),
                "ساعة" => date_get_component("ساعة", evaluated_args),
                "دقيقة" => date_get_component("دقيقة", evaluated_args),
                "ثانية" => date_get_component("ثانية", evaluated_args),
                "فرق_ايام" | "فرق_أيام" | "diff_days" => date_diff_days(evaluated_args),
                "اضف_ايام" | "أضف_أيام" | "add_days" => date_add_days(evaluated_args),
                "يوم_الاسبوع" | "يوم_الأسبوع" | "weekday" => date_weekday(evaluated_args),
                _ => Err(format!("الدالة '{}' غير معروفة في وحدة التاريخ", method_name)),
            }
        }
        "csv" | "سي_إس_في" | "سي_اس_في" => {
            let m = crate::diagnostics::normalize_arabic(method_name);
            match m.as_str() {
                "تحليل" | "تحليل_csv" | "اقرا_csv" | "اقرأ_csv" | "parse" => csv_parse(evaluated_args),
                "ترميز" | "ترميز_csv" | "اكتب_csv" | "encode" => csv_encode(evaluated_args),
                _ => Err(format!("الدالة '{}' غير معروفة في وحدة CSV", method_name)),
            }
        }
        _ => {
            if is_builtin(method_name) {
                call_builtin(method_name, evaluated_args)
            } else {
                Err(format!("الطريقة '{}' غير موجودة في الوحدة '{}'", method_name, name))
            }
        }
    }
}

fn math_factorial(args: Vec<Value>) -> Result<Value, String> {
    if args.is_empty() { return Err("مضروب تتطلب عدداً صحيحاً".into()); }
    let n = match args[0] {
        Value::Number(x) if x >= 0.0 && x.fract() == 0.0 => x as u64,
        _ => return Err("مضروب تتطلب عدداً صحيحاً غير سالب".into()),
    };
    if n > 170 {
        return Err("مضروب يتجاوز الحد الأقصى للأرقام العشرية".into());
    }
    let mut res = 1.0;
    for i in 2..=n {
        res *= i as f64;
    }
    finite_number(res)
}

fn math_gcd(args: Vec<Value>) -> Result<Value, String> {
    if args.len() < 2 { return Err("قاسم_مشترك تتطلب عددين".into()); }
    let a = match args[0] {
        Value::Number(x) if x.fract() == 0.0 => x.abs() as u64,
        _ => return Err("قاسم_مشترك تتطلب أعداداً صحيحة".into()),
    };
    let b = match args[1] {
        Value::Number(x) if x.fract() == 0.0 => x.abs() as u64,
        _ => return Err("قاسم_مشترك تتطلب أعداداً صحيحة".into()),
    };
    let mut x = a;
    let mut y = b;
    while y != 0 {
        let t = y;
        y = x % y;
        x = t;
    }
    Ok(Value::Number(x as f64))
}

fn math_lcm(args: Vec<Value>) -> Result<Value, String> {
    if args.len() < 2 { return Err("مضاعف_مشترك تتطلب عددين".into()); }
    let a = match args[0] {
        Value::Number(x) if x.fract() == 0.0 => x.abs() as u64,
        _ => return Err("مضاعف_مشترك تتطلب أعداداً صحيحة".into()),
    };
    let b = match args[1] {
        Value::Number(x) if x.fract() == 0.0 => x.abs() as u64,
        _ => return Err("مضاعف_مشترك تتطلب أعداداً صحيحة".into()),
    };
    if a == 0 || b == 0 {
        return Ok(Value::Number(0.0));
    }
    let mut x = a;
    let mut y = b;
    while y != 0 {
        let t = y;
        y = x % y;
        x = t;
    }
    let gcd = x;
    let lcm = (a / gcd) as f64 * b as f64;
    finite_number(lcm)
}

fn math_comb(args: Vec<Value>) -> Result<Value, String> {
    if args.len() < 2 { return Err("توافيق تتطلب (ن، ر)".into()); }
    let n = match args[0] {
        Value::Number(x) if x >= 0.0 && x.fract() == 0.0 => x as u64,
        _ => return Err("توافيق تتطلب أعداداً صحيحة موجبة".into()),
    };
    let r = match args[1] {
        Value::Number(x) if x >= 0.0 && x.fract() == 0.0 => x as u64,
        _ => return Err("توافيق تتطلب أعداداً صحيحة موجبة".into()),
    };
    if r > n {
        return Ok(Value::Number(0.0));
    }
    let k = r.min(n - r);
    let mut c = 1.0;
    for i in 1..=k {
        c = c * (n - k + i) as f64 / i as f64;
    }
    finite_number(c.round())
}

fn math_perm(args: Vec<Value>) -> Result<Value, String> {
    if args.len() < 2 { return Err("تباديل تتطلب (ن، ر)".into()); }
    let n = match args[0] {
        Value::Number(x) if x >= 0.0 && x.fract() == 0.0 => x as u64,
        _ => return Err("تباديل تتطلب أعداداً صحيحة موجبة".into()),
    };
    let r = match args[1] {
        Value::Number(x) if x >= 0.0 && x.fract() == 0.0 => x as u64,
        _ => return Err("تباديل تتطلب أعداداً صحيحة موجبة".into()),
    };
    if r > n {
        return Ok(Value::Number(0.0));
    }
    let mut p = 1.0;
    for i in 0..r {
        p *= (n - i) as f64;
    }
    finite_number(p)
}

fn math_log10(args: Vec<Value>) -> Result<Value, String> {
    if args.is_empty() { return Err("لوغاريتم10 تتطلب عدداً موجباً".into()); }
    match args[0] {
        Value::Number(x) if x > 0.0 => finite_number(x.log10()),
        _ => Err("لوغاريتم10 تتطلب عدداً أكبر من الصفر".into()),
    }
}

fn math_log2(args: Vec<Value>) -> Result<Value, String> {
    if args.is_empty() { return Err("لوغاريتم2 تتطلب عدداً موجباً".into()); }
    match args[0] {
        Value::Number(x) if x > 0.0 => finite_number(x.log2()),
        _ => Err("لوغاريتم2 تتطلب عدداً أكبر من الصفر".into()),
    }
}

fn math_radians(args: Vec<Value>) -> Result<Value, String> {
    if args.is_empty() { return Err("راديان تتطلب زاوية بالدرجات".into()); }
    match args[0] {
        Value::Number(deg) => finite_number(deg * (std::f64::consts::PI / 180.0)),
        _ => Err("راديان تتطلب عدداً".into()),
    }
}

fn math_degrees(args: Vec<Value>) -> Result<Value, String> {
    if args.is_empty() { return Err("درجات تتطلب زاوية بالراديان".into()); }
    match args[0] {
        Value::Number(rad) => finite_number(rad * (180.0 / std::f64::consts::PI)),
        _ => Err("درجات تتطلب عدداً".into()),
    }
}

fn math_isclose(args: Vec<Value>) -> Result<Value, String> {
    if args.len() < 2 { return Err("تقارب تتطلب عددين على الأقل للمقارنة".into()); }
    let a = match args[0] { Value::Number(x) => x, _ => return Err("تقارب تتطلب أرقاماً".into()) };
    let b = match args[1] { Value::Number(x) => x, _ => return Err("تقارب تتطلب أرقاماً".into()) };
    let rel_tol = if args.len() > 2 {
        match args[2] { Value::Number(x) => x, _ => 1e-9 }
    } else { 1e-9 };
    let abs_tol = if args.len() > 3 {
        match args[3] { Value::Number(x) => x, _ => 0.0 }
    } else { 0.0 };
    let diff = (a - b).abs();
    let tol = (rel_tol * a.abs().max(b.abs())).max(abs_tol);
    Ok(Value::Bool(diff <= tol))
}

fn extract_number_slice(val: &Value, name: &str) -> Result<Vec<f64>, String> {
    match val {
        Value::List(items) => {
            let borrowed = items.borrow();
            if borrowed.is_empty() {
                return Err(format!("{} لا تقبل قائمة فارغة", name));
            }
            let mut nums = Vec::with_capacity(borrowed.len());
            for item in borrowed.iter() {
                match item {
                    Value::Number(n) => nums.push(*n),
                    _ => return Err(format!("{} تتطلب قائمة من الأرقام فقط", name)),
                }
            }
            Ok(nums)
        }
        Value::Tuple(items) => {
            if items.is_empty() {
                return Err(format!("{} لا تقبل صفا فارغا", name));
            }
            let mut nums = Vec::with_capacity(items.len());
            for item in items.iter() {
                match item {
                    Value::Number(n) => nums.push(*n),
                    _ => return Err(format!("{} تتطلب صفا من الأرقام فقط", name)),
                }
            }
            Ok(nums)
        }
        _ => Err(format!("{} تتطلب قائمة أو صفا من الأرقام", name)),
    }
}

fn stats_median(args: Vec<Value>) -> Result<Value, String> {
    if args.is_empty() { return Err("وسيط تتطلب قائمة بيانات".into()); }
    let mut nums = extract_number_slice(&args[0], "وسيط")?;
    nums.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let n = nums.len();
    if n % 2 == 1 {
        Ok(Value::Number(nums[n / 2]))
    } else {
        let mid = (nums[n / 2 - 1] + nums[n / 2]) / 2.0;
        finite_number(mid)
    }
}

fn stats_mode(args: Vec<Value>) -> Result<Value, String> {
    if args.is_empty() { return Err("منوال تتطلب قائمة بيانات".into()); }
    let nums = extract_number_slice(&args[0], "منوال")?;
    let mut counts: Vec<(f64, usize)> = Vec::new();
    for &num in &nums {
        if let Some(entry) = counts.iter_mut().find(|(val, _)| (*val - num).abs() < 1e-12) {
            entry.1 += 1;
        } else {
            counts.push((num, 1));
        }
    }
    counts.sort_by(|a, b| b.1.cmp(&a.1));
    Ok(Value::Number(counts[0].0))
}

fn stats_variance(args: Vec<Value>) -> Result<Value, String> {
    if args.is_empty() { return Err("تباين تتطلب قائمة بيانات".into()); }
    let nums = extract_number_slice(&args[0], "تباين")?;
    if nums.len() < 2 {
        return Err("تباين تتطلب قيمتين إحصائيتين على الأقل".into());
    }
    let n = nums.len() as f64;
    let mean = nums.iter().sum::<f64>() / n;
    let sum_sq: f64 = nums.iter().map(|x| (x - mean).powi(2)).sum();
    finite_number(sum_sq / (n - 1.0))
}

fn stats_stdev(args: Vec<Value>) -> Result<Value, String> {
    if args.is_empty() { return Err("انحراف_معياري تتطلب قائمة بيانات".into()); }
    let var_val = stats_variance(args)?;
    match var_val {
        Value::Number(v) => finite_number(v.sqrt()),
        _ => Err("فشل حساب الانحراف المعياري".into()),
    }
}

fn stats_range(args: Vec<Value>) -> Result<Value, String> {
    if args.is_empty() { return Err("مدى تتطلب قائمة بيانات".into()); }
    let nums = extract_number_slice(&args[0], "مدى")?;
    let mut min = nums[0];
    let mut max = nums[0];
    for &x in &nums[1..] {
        if x < min { min = x; }
        if x > max { max = x; }
    }
    finite_number(max - min)
}

fn stats_geometric_mean(args: Vec<Value>) -> Result<Value, String> {
    if args.is_empty() { return Err("متوسط_هندسي تتطلب قائمة بيانات".into()); }
    let nums = extract_number_slice(&args[0], "متوسط_هندسي")?;
    for &x in &nums {
        if x <= 0.0 {
            return Err("متوسط_هندسي تتطلب أرقاماً موجبة تماماً".into());
        }
    }
    let n = nums.len() as f64;
    let log_sum: f64 = nums.iter().map(|x| x.ln()).sum();
    finite_number((log_sum / n).exp())
}

fn stats_harmonic_mean(args: Vec<Value>) -> Result<Value, String> {
    if args.is_empty() { return Err("متوسط_توافقي تتطلب قائمة بيانات".into()); }
    let nums = extract_number_slice(&args[0], "متوسط_توافقي")?;
    for &x in &nums {
        if x <= 0.0 {
            return Err("متوسط_توافقي تتطلب أرقاماً موجبة تماماً".into());
        }
    }
    let n = nums.len() as f64;
    let reciprocal_sum: f64 = nums.iter().map(|x| 1.0 / x).sum();
    finite_number(n / reciprocal_sum)
}

fn stats_correlation(args: Vec<Value>) -> Result<Value, String> {
    if args.len() < 2 { return Err("ارتباط تتطلب قائمتين رقميتين".into()); }
    let xs = extract_number_slice(&args[0], "ارتباط")?;
    let ys = extract_number_slice(&args[1], "ارتباط")?;
    if xs.len() != ys.len() {
        return Err("ارتباط تتطلب قائمتين متساويتي الطول".into());
    }
    if xs.len() < 2 {
        return Err("ارتباط تتطلب نقطتين على الأقل".into());
    }
    let n = xs.len() as f64;
    let mean_x = xs.iter().sum::<f64>() / n;
    let mean_y = ys.iter().sum::<f64>() / n;
    let mut num = 0.0;
    let mut den_x = 0.0;
    let mut den_y = 0.0;
    for i in 0..xs.len() {
        let dx = xs[i] - mean_x;
        let dy = ys[i] - mean_y;
        num += dx * dy;
        den_x += dx * dx;
        den_y += dy * dy;
    }
    let den = (den_x * den_y).sqrt();
    if den == 0.0 {
        return Err("الانحراف المعياري لأحد المتغيرين صفر، لا يمكن حساب الارتباط".into());
    }
    finite_number(num / den)
}

// ==========================================
// وظائف وحدة التاريخ والتقويم (Date & Time)
// ==========================================

fn civil_from_days(days: i64) -> (i32, u32, u32) {
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = (z - era * 146097) as u32;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y as i32, m, d)
}

fn days_from_civil(y: i32, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y } as i64;
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u32;
    let m_adj = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * m_adj + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + (doe as i64) - 719468
}

fn parse_ymd(s: &str) -> Result<(i32, u32, u32), String> {
    let parts: Vec<&str> = s.split('-').collect();
    if parts.len() != 3 {
        return Err(format!("تنسيق التاريخ غير صحيح '{}' المتوقع هو سسسس-شش-يي", s));
    }
    let y = parts[0].trim().parse::<i32>().map_err(|_| "سنة غير صحيحة")?;
    let m = parts[1].trim().parse::<u32>().map_err(|_| "شهر غير صحيح")?;
    let d = parts[2].trim().parse::<u32>().map_err(|_| "يوم غير صحيح")?;
    if m < 1 || m > 12 || d < 1 || d > 31 {
        return Err("قيم اليوم أو الشهر خارج النطاق الصحيح".into());
    }
    Ok((y, m, d))
}

fn date_today() -> Value {
    let now = std::time::SystemTime::now();
    let secs = match now.duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => d.as_secs() as i64,
        Err(_) => 0,
    };
    let days = secs / 86400;
    let (y, m, d) = civil_from_days(days);
    Value::Text(format!("{:04}-{:02}-{:02}", y, m, d))
}

fn date_now() -> Value {
    let now = std::time::SystemTime::now();
    let secs = match now.duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => d.as_secs() as i64,
        Err(_) => 0,
    };
    let days = secs / 86400;
    let (y, m, d) = civil_from_days(days);
    let rem = secs.rem_euclid(86400);
    let h = rem / 3600;
    let min = (rem % 3600) / 60;
    let s = rem % 60;
    Value::Text(format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}", y, m, d, h, min, s))
}

fn date_get_component(name: &str, args: Vec<Value>) -> Result<Value, String> {
    let secs = if args.is_empty() {
        let now = std::time::SystemTime::now();
        match now.duration_since(std::time::UNIX_EPOCH) {
            Ok(d) => d.as_secs() as i64,
            Err(_) => 0,
        }
    } else {
        match &args[0] {
            Value::Number(n) => *n as i64,
            Value::Text(s) => {
                let (y, m, d) = parse_ymd(s)?;
                days_from_civil(y, m, d) * 86400
            }
            _ => return Err("المعامل يجب أن يكون طابعاً زمنياً أو نص تاريخ".into()),
        }
    };
    let days = secs / 86400;
    let (y, m, d) = civil_from_days(days);
    let rem = secs.rem_euclid(86400);
    let h = (rem / 3600) as u32;
    let min = ((rem % 3600) / 60) as u32;
    let s = (rem % 60) as u32;

    match name {
        "سنة" | "عام" => Ok(Value::Number(y as f64)),
        "شهر" => Ok(Value::Number(m as f64)),
        "يوم" => Ok(Value::Number(d as f64)),
        "ساعة" => Ok(Value::Number(h as f64)),
        "دقيقة" => Ok(Value::Number(min as f64)),
        "ثانية" => Ok(Value::Number(s as f64)),
        _ => Err(format!("عنصر غير معروف: {}", name)),
    }
}

fn date_diff_days(args: Vec<Value>) -> Result<Value, String> {
    if args.len() < 2 {
        return Err("فرق_أيام تتطلب تاريخين بنمط 'سسسس-شش-يي'".into());
    }
    let s1 = match &args[0] { Value::Text(s) => s.as_str(), _ => return Err("التاريخ الأول يجب أن يكون نصاً".into()) };
    let s2 = match &args[1] { Value::Text(s) => s.as_str(), _ => return Err("التاريخ الثاني يجب أن يكون نصاً".into()) };
    let (y1, m1, d1) = parse_ymd(s1)?;
    let (y2, m2, d2) = parse_ymd(s2)?;
    let days1 = days_from_civil(y1, m1, d1);
    let days2 = days_from_civil(y2, m2, d2);
    Ok(Value::Number((days1 - days2) as f64))
}

fn date_add_days(args: Vec<Value>) -> Result<Value, String> {
    if args.len() < 2 {
        return Err("أضف_أيام تتطلب تاريخاً وعدد الأيام".into());
    }
    let s = match &args[0] { Value::Text(s) => s.as_str(), _ => return Err("التاريخ يجب أن يكون نصاً".into()) };
    let n = match args[1] { Value::Number(x) => x as i64, _ => return Err("عدد الأيام يجب أن يكون رقماً".into()) };
    let (y, m, d) = parse_ymd(s)?;
    let days = days_from_civil(y, m, d) + n;
    let (ny, nm, nd) = civil_from_days(days);
    Ok(Value::Text(format!("{:04}-{:02}-{:02}", ny, nm, nd)))
}

fn date_weekday(args: Vec<Value>) -> Result<Value, String> {
    let days = if args.is_empty() {
        let now = std::time::SystemTime::now();
        let secs = match now.duration_since(std::time::UNIX_EPOCH) {
            Ok(d) => d.as_secs() as i64,
            Err(_) => 0,
        };
        secs / 86400
    } else {
        match &args[0] {
            Value::Text(s) => {
                let (y, m, d) = parse_ymd(s)?;
                days_from_civil(y, m, d)
            }
            Value::Number(n) => (*n as i64) / 86400,
            _ => return Err("يوم_الأسبوع تتطلب نص تاريخ 'سسسس-شش-يي' أو طابع زمني".into()),
        }
    };
    let day_idx = (days + 4).rem_euclid(7);
    let name = match day_idx {
        0 => "الأحد",
        1 => "الإثنين",
        2 => "الثلاثاء",
        3 => "الأربعاء",
        4 => "الخميس",
        5 => "الجمعة",
        _ => "السبت",
    };
    Ok(Value::Text(name.to_string()))
}

// ==========================================
// وظائف وحدة CSV (Comma-Separated Values)
// ==========================================

fn csv_parse(args: Vec<Value>) -> Result<Value, String> {
    if args.is_empty() {
        return Err("تحليل_csv تتطلب نصاً بتنسيق CSV".into());
    }
    let raw = match &args[0] {
        Value::Text(s) => s.as_str(),
        _ => return Err("تحليل_csv تتطلب نصاً".into()),
    };
    let delim = if args.len() > 1 {
        match &args[1] {
            Value::Text(d) if !d.is_empty() => d.chars().next().unwrap(),
            _ => ',',
        }
    } else {
        ','
    };

    let mut rows: Vec<Value> = Vec::new();
    let mut current_row: Vec<Value> = Vec::new();
    let mut current_field = String::new();
    let mut in_quotes = false;
    let mut chars = raw.chars().peekable();

    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    current_field.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                current_field.push(ch);
            }
        } else if ch == '"' {
            in_quotes = true;
        } else if ch == delim {
            let field_val = match current_field.trim().parse::<f64>() {
                Ok(n) if !current_field.trim().is_empty() => Value::Number(n),
                _ => Value::Text(current_field.clone()),
            };
            current_row.push(field_val);
            current_field.clear();
        } else if ch == '\n' {
            if current_field.ends_with('\r') {
                current_field.pop();
            }
            let field_val = match current_field.trim().parse::<f64>() {
                Ok(n) if !current_field.trim().is_empty() => Value::Number(n),
                _ => Value::Text(current_field.clone()),
            };
            current_row.push(field_val);
            current_field.clear();
            rows.push(Value::list(std::mem::take(&mut current_row)));
        } else if ch != '\r' {
            current_field.push(ch);
        }
    }

    if !current_field.is_empty() || !current_row.is_empty() {
        let field_val = match current_field.trim().parse::<f64>() {
            Ok(n) if !current_field.trim().is_empty() => Value::Number(n),
            _ => Value::Text(current_field.clone()),
        };
        current_row.push(field_val);
        rows.push(Value::list(current_row));
    }

    Ok(Value::list(rows))
}

fn csv_encode(args: Vec<Value>) -> Result<Value, String> {
    if args.is_empty() {
        return Err("ترميز_csv تتطلب قائمة من الصفوف".into());
    }
    let delim = if args.len() > 1 {
        match &args[1] {
            Value::Text(d) if !d.is_empty() => d.as_str(),
            _ => ",",
        }
    } else {
        ","
    };

    let rows = match &args[0] {
        Value::List(r) => r.borrow().clone(),
        _ => return Err("ترميز_csv تتطلب قائمة من الصفوف".into()),
    };

    let mut out = String::new();
    for (r_idx, row_val) in rows.iter().enumerate() {
        let cells = match row_val {
            Value::List(c) => c.borrow().clone(),
            _ => return Err("كل صف في جدول CSV يجب أن يكون قائمة".into()),
        };
        for (c_idx, cell) in cells.iter().enumerate() {
            if c_idx > 0 {
                out.push_str(delim);
            }
            let text = match cell {
                Value::Number(n) => format!("{}", n),
                Value::Text(s) => s.clone(),
                Value::Bool(b) => if *b { "صحيح".into() } else { "خطأ".into() },
                Value::Null => String::new(),
                other => format!("{:?}", other),
            };
            let needs_quotes = text.contains(delim) || text.contains('"') || text.contains('\n') || text.contains('\r');
            if needs_quotes {
                out.push('"');
                out.push_str(&text.replace('"', "\"\""));
                out.push('"');
            } else {
                out.push_str(&text);
            }
        }
        if r_idx + 1 < rows.len() {
            out.push('\n');
        }
    }
    Ok(Value::Text(out))
}

#[cfg(test)]
mod web_server_tests {
    use super::*;
    use std::io::{Read, Write};

    fn hit(port: u16) -> String {
        let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).expect("connect");
        stream.write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n").expect("write");
        let mut response = String::new();
        let mut reader = stream.take(8192);
        let _ = reader.read_to_string(&mut response);
        response
    }

    #[test]
    fn default_serves_more_than_one_request() {
        let port = 18321u16;
        std::thread::spawn(move || {
            let args = vec![Value::Number(port as f64), Value::map(vec![("/".to_string(), Value::Text("<h1>مرحبا</h1>".to_string()))])];
            let _ = web_server_builtin(args);
        });
        std::thread::sleep(std::time::Duration::from_millis(400));
        let first = hit(port);
        assert!(first.starts_with("HTTP/1.1 200"), "first response: {:?}", first);
        let second = hit(port);
        assert!(second.starts_with("HTTP/1.1 200"), "second response: {:?}", second);
        assert!(second.contains("مرحبا"), "body: {:?}", second);
    }

    #[test]
    fn explicit_limit_is_honoured() {
        let port = 18322u16;
        let handle = std::thread::spawn(move || {
            let args = vec![Value::Number(port as f64), Value::map(vec![("/".to_string(), Value::Text("<h1>مرحبا</h1>".to_string()))]), Value::Number(1.0)];
            let _ = web_server_builtin(args);
        });
        std::thread::sleep(std::time::Duration::from_millis(400));
        let first = hit(port);
        assert!(first.starts_with("HTTP/1.1 200"), "first response: {:?}", first);
        handle.join().expect("server thread finishes after one request");
        assert!(std::net::TcpStream::connect(("127.0.0.1", port)).is_err(), "server should be closed after its limit");
    }
}
