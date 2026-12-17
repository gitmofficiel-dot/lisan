use crate::ast::{Expr, Op, Stmt};
use crate::bytecode::{Chunk, OpCode};
use crate::runtime::Value;
use std::collections::HashMap;

/// الآلة الافتراضية المكدسية لتشغيل بايت كود لسان (Lisan Stack VM)
pub struct VM {
    stack: Vec<Value>,
    globals: HashMap<String, Value>,
    /// نطاقات المتغيرات المحلية: نطاق لكل استدعاء دالة أو طريقة، الأعمق آخراً
    locals: Vec<HashMap<String, Value>>,
    output: Vec<String>,
    frames: Vec<Frame>,
    /// مجلد الملف المصدر الجاري تشغيله، لحل الاستيرادات النسبية
    base_dir: Option<std::path::PathBuf>,
    /// قيمة أرجع المعلّقة أثناء فك الكتل الفرعية
    pending_return: Option<Value>,
    /// إشارة توقف أو متابعة معلّقة من كتلة داخلية
    loop_signal: Option<LoopSignal>,
    /// عدّاد معرّفات تنفيذ أجسام الدوال (تُميّز كل استدعاء عن المستوى الأعلى)
    next_body_id: usize,
    /// عدّاد معرّفات الكتل الفرعية (فريد لكل تنفيذ)
    next_block_id: usize,
}

/// إشارة تحكم قادمة من كتلة داخلية إلى الحلقة التي تحتويها
#[derive(Debug, Clone, Copy, PartialEq)]
enum LoopSignal {
    Break,
    Continue,
}

/// إطار استدعاء دالة: أين نعود، وما الكائن الذي يعود من باني الصنف
struct Frame {
    return_ip: usize,
    /// عند استدعاء باني صنف: الكائن الذي يعود كنتيجة الاستدعاء
    instance: Option<Value>,
    /// معرّف الكتلة التي أجرت الاستدعاء: تحدد أي كتلة تستهلك العودة
    caller_chunk: usize,
}

/// نتيجة تنفيذ كتلة فرعية بالنسبة لجملة أرجع
enum BlockExit {
    /// لا عودة معلّقة: تابع التنفيذ بعد الكتلة
    Normal,
    /// تمت العودة هنا: تابع من نقطة العودة المضبوطة
    Resumed,
    /// العودة تخص كتلة أعلى: واصل فك الكتل
    Unwind,
}

const MAX_CALL_DEPTH: usize = 512;

impl Default for VM {
    fn default() -> Self {
        Self {
            stack: Vec::with_capacity(256),
            globals: HashMap::new(),
            locals: Vec::new(),
            output: Vec::new(),
            frames: Vec::new(),
            base_dir: None,
            pending_return: None,
            loop_signal: None,
            next_body_id: 0,
            next_block_id: 0,
        }
    }
}

impl VM {
    pub fn new() -> Self {
        Self::default()
    }

    /// تشغيل كود مصدري عبر محرك البايت كود VM
    pub fn run_source(&mut self, source: &str) -> Result<Vec<String>, String> {
        let tokens = crate::lexer::tokenize(source)?;
        let statements = crate::parser::parse(tokens)?;
        let chunk = Compiler::compile(&statements, self.base_dir.clone())?;
        self.interpret(&chunk)
    }

    /// تشغيل ملف لسان، مع حل الاستيرادات النسبية من مجلد الملف نفسه
    pub fn run_file(&mut self, path: impl AsRef<std::path::Path>) -> Result<Vec<String>, String> {
        let path = path.as_ref();
        let source = std::fs::read_to_string(path)
            .map_err(|e| format!("تعذرت قراءة الملف '{}': {}", path.display(), e))?;
        self.base_dir = path.parent().map(|p| p.to_path_buf());
        self.run_source(&source)
    }

    /// تنفيذ كتلة بايت كود مجمعة
    pub fn interpret(&mut self, chunk: &Chunk) -> Result<Vec<String>, String> {
        self.output.clear();
        let root = chunk.clone();
        self.run(chunk, &root, 0, 0)?;
        Ok(self.output.clone())
    }

    /// ينفّذ كتلة واحدة دون مسح المخرجات السابقة (تستخدمها الكتل الفرعية).
    /// `root` هي الكتلة الأم التي تحمل جدول الكتل الفرعية والدوال.
    fn run(&mut self, chunk: &Chunk, root: &Chunk, depth: usize, chunk_id: usize) -> Result<(), String> {
        self.run_from(chunk, root, depth, chunk_id, 0)
    }

    /// ينفّذ كتلة ابتداءً من تعليمة محددة (أجسام الدوال تعيش في الكتلة الجذرية)
    fn run_from(&mut self, chunk: &Chunk, root: &Chunk, depth: usize, chunk_id: usize, start: usize) -> Result<(), String> {
        let mut ip = start;
        let len = chunk.instructions.len();

        while ip < len {
            let op = &chunk.instructions[ip];
            match op {
                OpCode::Constant(idx) => {
                    self.stack.push(chunk.constants[*idx].clone());
                }
                OpCode::Null => self.stack.push(Value::Null),
                OpCode::True => self.stack.push(Value::Bool(true)),
                OpCode::False => self.stack.push(Value::Bool(false)),

                OpCode::Add => {
                    let b = self.pop()?;
                    let a = self.pop()?;
                    match (a, b) {
                        (Value::Number(x), Value::Number(y)) => self.stack.push(Value::Number(x + y)),
                        (Value::Text(x), Value::Text(y)) => self.stack.push(Value::Text(x + &y)),
                        (Value::Text(x), y) => self.stack.push(Value::Text(x + &y.to_string())),
                        (x, Value::Text(y)) => self.stack.push(Value::Text(x.to_string() + &y)),
                        _ => return Err("عملية الجمع تتطلب أرقاماً أو نصوصاً".into()),
                    }
                }
                OpCode::Subtract => {
                    let b = self.pop_number("الطرح")?;
                    let a = self.pop_number("الطرح")?;
                    self.stack.push(Value::Number(a - b));
                }
                OpCode::Multiply => {
                    let b = self.pop_number("الضرب")?;
                    let a = self.pop_number("الضرب")?;
                    self.stack.push(Value::Number(a * b));
                }
                OpCode::Divide => {
                    let b = self.pop_number("القسمة")?;
                    let a = self.pop_number("القسمة")?;
                    if b == 0.0 {
                        return Err("لا يمكن القسمة على الصفر!".into());
                    }
                    self.stack.push(Value::Number(a / b));
                }
                OpCode::Modulo => {
                    let b = self.pop_number("باقي القسمة")?;
                    let a = self.pop_number("باقي القسمة")?;
                    if b == 0.0 {
                        return Err("لا يمكن حساب باقي القسمة على الصفر!".into());
                    }
                    self.stack.push(Value::Number(a % b));
                }
                OpCode::Power => {
                    let b = self.pop_number("الأس")?;
                    let a = self.pop_number("الأس")?;
                    self.stack.push(Value::Number(a.powf(b)));
                }
                OpCode::Negate => {
                    let a = self.pop_number("السالب")?;
                    self.stack.push(Value::Number(-a));
                }
                OpCode::Not => {
                    let a = self.pop()?;
                    match a {
                        Value::Bool(b) => self.stack.push(Value::Bool(!b)),
                        _ => return Err("عملية 'ليس' تتطلب قيمة منطقية".into()),
                    }
                }
                OpCode::Equal => {
                    let b = self.pop()?;
                    let a = self.pop()?;
                    self.stack.push(Value::Bool(a == b));
                }
                OpCode::NotEqual => {
                    let b = self.pop()?;
                    let a = self.pop()?;
                    self.stack.push(Value::Bool(a != b));
                }
                OpCode::Greater => {
                    let b = self.pop_number("المقارنة أكبر من")?;
                    let a = self.pop_number("المقارنة أكبر من")?;
                    self.stack.push(Value::Bool(a > b));
                }
                OpCode::GreaterEqual => {
                    let b = self.pop_number("المقارنة أكبر من أو يساوي")?;
                    let a = self.pop_number("المقارنة أكبر من أو يساوي")?;
                    self.stack.push(Value::Bool(a >= b));
                }
                OpCode::Less => {
                    let b = self.pop_number("المقارنة أصغر من")?;
                    let a = self.pop_number("المقارنة أصغر من")?;
                    self.stack.push(Value::Bool(a < b));
                }
                OpCode::LessEqual => {
                    let b = self.pop_number("المقارنة أصغر من أو يساوي")?;
                    let a = self.pop_number("المقارنة أصغر من أو يساوي")?;
                    self.stack.push(Value::Bool(a <= b));
                }
                OpCode::In => {
                    let container = self.pop()?;
                    let item = self.pop()?;
                    let res = match &container {
                        Value::List(l) => l.borrow().contains(&item),
                        Value::Tuple(t) => t.contains(&item),
                        Value::Set(s) => s.borrow().contains(&item),
                        Value::Map(m) => {
                            if let Value::Text(ref k) = item {
                                m.borrow().iter().any(|(mk, _)| mk == k)
                            } else {
                                false
                            }
                        }
                        Value::Text(t) => {
                            if let Value::Text(ref needle) = item {
                                t.contains(needle.as_str())
                            } else {
                                false
                            }
                        }
                        _ => return Err("معامل 'في' يتطلب قائمة أو صفاً أو مجموعة أو قاموساً أو نصاً".into()),
                    };
                    self.stack.push(Value::Bool(res));
                }
                OpCode::NotIn => {
                    let container = self.pop()?;
                    let item = self.pop()?;
                    let res = match &container {
                        Value::List(l) => !l.borrow().contains(&item),
                        Value::Tuple(t) => !t.contains(&item),
                        Value::Set(s) => !s.borrow().contains(&item),
                        Value::Map(m) => {
                            if let Value::Text(ref k) = item {
                                !m.borrow().iter().any(|(mk, _)| mk == k)
                            } else {
                                true
                            }
                        }
                        Value::Text(t) => {
                            if let Value::Text(ref needle) = item {
                                !t.contains(needle.as_str())
                            } else {
                                true
                            }
                        }
                        _ => return Err("معامل 'ليس في' يتطلب قائمة أو صفاً أو مجموعة أو قاموساً أو نصاً".into()),
                    };
                    self.stack.push(Value::Bool(res));
                }

                OpCode::DefineGlobal(name) => {
                    let val = self.pop()?;
                    self.globals.insert(name.clone(), val);
                }
                OpCode::DefineLocal(name) => {
                    let val = self.pop()?;
                    self.define_var(name, val);
                }
                OpCode::UnpackDefine(names) => {
                    let container = self.pop()?;
                    let items = match container {
                        Value::List(l) => l.borrow().clone(),
                        Value::Tuple(t) => t.clone(),
                        _ => return Err("فك التعبئة في البايت كود يتطلب قائمة أو صفاً".into()),
                    };
                    if items.len() != names.len() {
                        return Err(format!("فشل فك التعبئة في البايت كود: عدد المتغيرات ({}) لا يطابق عدد العناصر ({})", names.len(), items.len()));
                    }
                    for (name, item) in names.iter().zip(items) {
                        self.define_var(name, item);
                    }
                }
                OpCode::UnpackAssign(names) => {
                    let container = self.pop()?;
                    let items = match container {
                        Value::List(l) => l.borrow().clone(),
                        Value::Tuple(t) => t.clone(),
                        _ => return Err("فك التعبئة في البايت كود يتطلب قائمة أو صفاً".into()),
                    };
                    if items.len() != names.len() {
                        return Err(format!("فشل فك التعبئة في البايت كود: عدد المتغيرات ({}) لا يطابق عدد العناصر ({})", names.len(), items.len()));
                    }
                    for (name, item) in names.iter().zip(items) {
                        if !self.assign_var(name, item) {
                            return Err(format!("لا يمكن الإسناد لمتغير غير معرّف: '{}'", name));
                        }
                    }
                }
                OpCode::GetGlobal(name) => {
                    if let Some(val) = self.lookup_var(name) {
                        self.stack.push(val);
                    } else if let Some(constant) = builtin_constant(name) {
                        self.stack.push(constant);
                    } else {
                        let mut available: Vec<&str> = Vec::new();
                        for scope in &self.locals {
                            for key in scope.keys() {
                                available.push(key.as_str());
                            }
                        }
                        for key in self.globals.keys() {
                            available.push(key.as_str());
                        }
                        return Err(crate::diagnostics::suggest_variable_error(name, &available));
                    }
                }
                OpCode::SetGlobal(name) => {
                    let val = self.peek()?.clone();
                    if !self.assign_var(name, val) {
                        return Err(format!("لا يمكن الإسناد لمتغير غير معرّف: '{}'", name));
                    }
                }

                OpCode::Jump(dest) => {
                    ip = *dest;
                    continue;
                }
                OpCode::JumpIfFalse(dest) => {
                    let cond = self.pop()?;
                    match cond {
                        Value::Bool(false) => {
                            ip = *dest;
                            continue;
                        }
                        Value::Bool(true) => {}
                        _ => return Err("الشرط في جملة التحكم يتطلب قيمة منطقية".into()),
                    }
                }
                OpCode::IterInit => {
                    let iter_val = self.pop()?;
                    let items_list = match iter_val {
                        Value::List(items) => Value::List(items),
                        Value::Tuple(items) => Value::list(items),
                        Value::Set(items) => Value::list(items.borrow().clone()),
                        Value::Text(t) => {
                            let chars = t.chars().map(|c| Value::Text(c.to_string())).collect();
                            Value::list(chars)
                        }
                        other => return Err(format!("حلقة لكل أو التوليد المختصر تتطلب قائمة أو صفاً أو مجموعة أو نصاً، ووصلها {}", type_name(&other))),
                    };
                    self.stack.push(items_list);
                    self.stack.push(Value::Number(0.0));
                }
                OpCode::IterNext(var_name, end_dest) => {
                    let idx_val = self.stack.pop().ok_or("فقدان فهرس التكرار")?;
                    let list_val = self.stack.last().cloned().ok_or("فقدان قائمة التكرار")?;
                    match (&list_val, &idx_val) {
                        (Value::List(items), Value::Number(n)) => {
                            let idx = *n as usize;
                            let borrowed = items.borrow();
                            if idx < borrowed.len() {
                                let item = borrowed[idx].clone();
                                drop(borrowed);
                                self.define_var(var_name, item);
                                self.stack.push(Value::Number((idx + 1) as f64));
                            } else {
                                self.stack.push(idx_val);
                                ip = *end_dest;
                                continue;
                            }
                        }
                        _ => return Err("بيانات تكرار غير صحيحة".into()),
                    }
                }
                OpCode::IterPop => {
                    let _ = self.stack.pop();
                    let _ = self.stack.pop();
                }

                OpCode::BuildList(count) => {
                    let mut items = Vec::with_capacity(*count);
                    for _ in 0..*count {
                        items.push(self.pop()?);
                    }
                    items.reverse();
                    self.stack.push(Value::list(items));
                }
                OpCode::BuildMap(count) => {
                    let mut pairs = Vec::with_capacity(*count);
                    for _ in 0..*count {
                        let val = self.pop()?;
                        let key = match self.pop()? {
                            Value::Text(k) => k,
                            _ => return Err("مفتاح القاموس يجب أن يكون نصاً".into()),
                        };
                        pairs.push((key, val));
                    }
                    pairs.reverse();
                    self.stack.push(Value::map(pairs));
                }
                OpCode::GetIndex => {
                    let index = self.pop()?;
                    let target = self.pop()?;
                    match target {
                        Value::List(items) => match index {
                            Value::Number(n) if n >= 0.0 && n.fract() == 0.0 => {
                                let idx = n as usize;
                                let borrowed = items.borrow();
                                if let Some(item) = borrowed.get(idx) {
                                    self.stack.push(item.clone());
                                } else {
                                    return Err(format!("الفهرس {} خارج حدود القائمة", idx));
                                }
                            }
                            _ => return Err("فهرس القائمة يجب أن يكون عدداً صحيحاً موجباً".into()),
                        },
                        Value::Map(pairs) => match index {
                            Value::Text(key) => {
                                let borrowed = pairs.borrow();
                                if let Some((_, val)) = borrowed.iter().find(|(k, _)| k == &key) {
                                    self.stack.push(val.clone());
                                } else {
                                    let available: Vec<&str> = borrowed.iter().map(|(k, _)| k.as_str()).collect();
                                    return Err(crate::diagnostics::suggest_dict_key_error(&key, &available));
                                }
                            }
                            _ => return Err("مفتاح القاموس يجب أن يكون نصاً".into()),
                        },
                        Value::Tuple(items) => match index {
                            Value::Number(n) if n >= 0.0 && n.fract() == 0.0 => {
                                let idx = n as usize;
                                if let Some(item) = items.get(idx) {
                                    self.stack.push(item.clone());
                                } else {
                                    return Err(format!("الفهرس {} خارج حدود الصف", idx));
                                }
                            }
                            _ => return Err("فهرس الصف يجب أن يكون عدداً صحيحاً موجباً".into()),
                        },
                        _ => return Err("الفهرسة مدعومة فقط للقوائم والقواميس والصفوف".into()),
                    }
                }
                OpCode::SetIndex(var_name) => {
                    let val = self.pop()?;
                    let index = self.pop()?;
                    self.stack.push(val.clone());
                    if let Some(target) = self.lookup_var(var_name) {
                        match &target {
                            Value::List(items) => match index {
                                Value::Number(n) if n >= 0.0 && n.fract() == 0.0 => {
                                    let idx = n as usize;
                                    let mut borrowed = items.borrow_mut();
                                    if idx < borrowed.len() {
                                        borrowed[idx] = val.clone();
                                    } else {
                                        return Err(format!("الفهرس {} خارج حدود القائمة", idx));
                                    }
                                }
                                _ => return Err("فهرس القائمة يجب أن يكون عدداً صحيحاً".into()),
                            },
                            Value::Map(pairs) => match index {
                                Value::Text(key) => {
                                    let mut borrowed = pairs.borrow_mut();
                                    if let Some((_, v)) = borrowed.iter_mut().find(|(k, _)| k == &key) {
                                        *v = val.clone();
                                    } else {
                                        borrowed.push((key, val.clone()));
                                    }
                                }
                                _ => return Err("مفتاح القاموس يجب أن يكون نصاً".into()),
                            },
                            _ => return Err("الفهرسة مدعومة للقوائم والقواميس فقط".into()),
                        }
                    } else {
                        return Err(format!("متغير غير معرّف: '{}'", var_name));
                    }
                }

                OpCode::Slice => {
                    let step_val = match self.pop()? {
                        Value::Number(n) => Some(n as i64),
                        Value::Null => None,
                        _ => return Err("خطوة التقطيع يجب أن تكون عدداً".into()),
                    };
                    let end_val = match self.pop()? {
                        Value::Number(n) => Some(n as i64),
                        Value::Null => None,
                        _ => return Err("نهاية التقطيع يجب أن تكون عدداً".into()),
                    };
                    let start_val = match self.pop()? {
                        Value::Number(n) => Some(n as i64),
                        Value::Null => None,
                        _ => return Err("بداية التقطيع يجب أن تكون عدداً".into()),
                    };
                    let target = self.pop()?;
                    let res = match target {
                        Value::List(items) => {
                            let borrowed = items.borrow();
                            let indices = crate::runtime::compute_slice_indices(borrowed.len(), start_val, end_val, step_val)?;
                            let sliced: Vec<Value> = indices.iter().map(|&i| borrowed[i].clone()).collect();
                            Value::list(sliced)
                        }
                        Value::Tuple(items) => {
                            let indices = crate::runtime::compute_slice_indices(items.len(), start_val, end_val, step_val)?;
                            let sliced: Vec<Value> = indices.iter().map(|&i| items[i].clone()).collect();
                            Value::Tuple(sliced)
                        }
                        Value::Text(text) => {
                            let chars: Vec<char> = text.chars().collect();
                            let indices = crate::runtime::compute_slice_indices(chars.len(), start_val, end_val, step_val)?;
                            let sliced: String = indices.iter().map(|&i| chars[i]).collect();
                            Value::Text(sliced)
                        }
                        _ => return Err("التقطيع متاح فقط للقوائم والصفوف والنصوص".into()),
                    };
                    self.stack.push(res);
                }

                OpCode::ListAppend(depth) => {
                    let val = self.pop()?;
                    let stack_len = self.stack.len();
                    if stack_len < *depth {
                        return Err("مكدس الآلة الافتراضية غير كافٍ لإضافة عنصر التوليد المختصر".into());
                    }
                    let target_idx = stack_len - *depth;
                    match &self.stack[target_idx] {
                        Value::List(l) => {
                            l.borrow_mut().push(val);
                        }
                        _ => return Err("الهدف في التوليد المختصر ليس قائمة".into()),
                    }
                }

                OpCode::GetProperty(name) => {
                    let target = self.pop()?;
                    match target {
                        Value::Map(m) => {
                            let borrowed = m.borrow();
                            if let Some((_, v)) = borrowed.iter().find(|(k, _)| k == name) {
                                self.stack.push(v.clone());
                            } else {
                                self.stack.push(Value::Null);
                            }
                        }
                        Value::Instance { fields, .. } => {
                            let borrowed = fields.borrow();
                            if let Some((_, v)) = borrowed.iter().find(|(k, _)| k == name) {
                                self.stack.push(v.clone());
                            } else {
                                self.stack.push(Value::Null);
                            }
                        }
                        Value::Module { exports, .. } => {
                            let borrowed = exports.borrow();
                            if let Some((_, v)) = borrowed.iter().find(|(k, _)| k == name) {
                                self.stack.push(v.clone());
                            } else {
                                self.stack.push(Value::Null);
                            }
                        }
                        _ => return Err(format!("لا يمكن قراءة الخاصية '{}' من هذا النوع في البايت كود", name)),
                    }
                }

                OpCode::SetProperty(name) => {
                    let val = self.pop()?;
                    let target = self.pop()?;
                    match target {
                        Value::Map(m) => {
                            let mut borrowed = m.borrow_mut();
                            if let Some((_, v)) = borrowed.iter_mut().find(|(k, _)| k == name) {
                                *v = val.clone();
                            } else {
                                borrowed.push((name.clone(), val.clone()));
                            }
                            self.stack.push(val);
                        }
                        Value::Instance { fields, .. } => {
                            let mut borrowed = fields.borrow_mut();
                            if let Some((_, v)) = borrowed.iter_mut().find(|(k, _)| k == name) {
                                *v = val.clone();
                            } else {
                                borrowed.push((name.clone(), val.clone()));
                            }
                            self.stack.push(val);
                        }
                        _ => return Err(format!("لا يمكن تعديل الخاصية '{}' في هذا النوع في البايت كود", name)),
                    }
                }

                OpCode::CallMethod(name, arg_count) => {
                    let mut args = Vec::with_capacity(*arg_count);
                    for _ in 0..*arg_count {
                        args.push(self.pop()?);
                    }
                    args.reverse();
                    let target = self.pop()?;
                    let res = match target {
                        Value::List(items) => {
                            match name.as_str() {
                                "طول" if args.is_empty() => Value::Number(items.borrow().len() as f64),
                                "أضف" | "اضف" | "ألحق" | "الحق" if args.len() == 1 => {
                                    items.borrow_mut().push(args[0].clone());
                                    Value::List(items.clone())
                                }
                                "احذف" if args.len() == 1 => {
                                    let idx = match &args[0] {
                                        Value::Number(n) if *n >= 0.0 && n.fract() == 0.0 => *n as usize,
                                        _ => return Err("فهرس الحذف يجب أن يكون عدداً صحيحاً".into()),
                                    };
                                    let mut borrowed = items.borrow_mut();
                                    if idx >= borrowed.len() {
                                        return Err(format!("فهرس الحذف {} خارج حدود القائمة", idx));
                                    }
                                    borrowed.remove(idx)
                                }
                                "أدرج" | "ادرج" if args.len() == 2 => {
                                    let idx = match &args[0] {
                                        Value::Number(n) if *n >= 0.0 && n.fract() == 0.0 => *n as usize,
                                        _ => return Err("فهرس الإدراج يجب أن يكون عدداً صحيحاً".into()),
                                    };
                                    let mut borrowed = items.borrow_mut();
                                    if idx > borrowed.len() {
                                        return Err(format!("فهرس الإدراج {} خارج حدود القائمة", idx));
                                    }
                                    borrowed.insert(idx, args[1].clone());
                                    drop(borrowed);
                                    Value::List(items.clone())
                                }
                                "تمديد" | "مدد" if args.len() == 1 => {
                                    let to_add: Vec<Value> = match &args[0] {
                                        Value::List(other) => other.borrow().clone(),
                                        Value::Tuple(other) => other.clone(),
                                        _ => return Err("طريقة تمديد تتطلب قائمة أو صفاً".into()),
                                    };
                                    items.borrow_mut().extend(to_add);
                                    Value::List(items.clone())
                                }
                                "مسح" if args.is_empty() => {
                                    items.borrow_mut().clear();
                                    Value::List(items.clone())
                                }
                                "نسخ" if args.is_empty() => {
                                    let copy = items.borrow().clone();
                                    Value::list(copy)
                                }
                                "عكس" if args.is_empty() => {
                                    let mut rev = items.borrow().clone();
                                    rev.reverse();
                                    Value::list(rev)
                                }
                                "فرز" if args.is_empty() => {
                                    let mut sorted = items.borrow().clone();
                                    sorted.sort_by(|a, b| match (a, b) {
                                        (Value::Number(x), Value::Number(y)) => x.partial_cmp(y).unwrap_or(std::cmp::Ordering::Equal),
                                        (Value::Text(x), Value::Text(y)) => x.cmp(y),
                                        _ => std::cmp::Ordering::Equal,
                                    });
                                    Value::list(sorted)
                                }
                                "مجموع" if args.is_empty() => {
                                    let mut sum = 0.0;
                                    for it in items.borrow().iter() {
                                        match it {
                                            Value::Number(n) => sum += n,
                                            _ => return Err("طريقة مجموع تتطلب قائمة أرقام".into()),
                                        }
                                    }
                                    Value::Number(sum)
                                }
                                "طبّق" | "طبق" if args.len() == 1 => {
                                    let (params, index) = match &args[0] {
                                        Value::LambdaRef(index) => (root.block_params.get(*index).cloned().unwrap_or_default(), *index),
                                        _ => return Err("طريقة طبّق تتطلب دالة كمعامل".into()),
                                    };
                                    let snapshot = items.borrow().clone();
                                    let mut mapped = Vec::with_capacity(snapshot.len());
                                    for item in snapshot {
                                        let value = self.call_lambda_value(root, index, &params, vec![item], chunk_id)?;
                                        mapped.push(value);
                                    }
                                    Value::list(mapped)
                                }
                                "رشّح" | "رشح" if args.len() == 1 => {
                                    let (params, index) = match &args[0] {
                                        Value::LambdaRef(index) => (root.block_params.get(*index).cloned().unwrap_or_default(), *index),
                                        _ => return Err("طريقة رشّح تتطلب دالة كمعامل".into()),
                                    };
                                    let snapshot = items.borrow().clone();
                                    let mut filtered = Vec::new();
                                    for item in snapshot {
                                        match self.call_lambda_value(root, index, &params, vec![item.clone()], chunk_id)? {
                                            Value::Bool(true) => filtered.push(item),
                                            Value::Bool(false) => {}
                                            _ => return Err("دالة الترشيح في رشّح يجب أن ترجع قيمة منطقية".into()),
                                        }
                                    }
                                    Value::list(filtered)
                                }
                                "اختزل" if args.len() == 2 => {
                                    let (params, index) = match &args[1] {
                                        Value::LambdaRef(index) => (root.block_params.get(*index).cloned().unwrap_or_default(), *index),
                                        _ => return Err("طريقة اختزل تتطلب قيمة ابتدائية ودالة ثنائية".into()),
                                    };
                                    let snapshot = items.borrow().clone();
                                    let mut acc = args[0].clone();
                                    for item in snapshot {
                                        acc = self.call_lambda_value(root, index, &params, vec![acc, item], chunk_id)?;
                                    }
                                    acc
                                }
                                other => return Err(format!("الطريقة '{}' غير مدعومة للقوائم في البايت كود", other)),
                            }
                        }
                        Value::Map(pairs) => {
                            match name.as_str() {
                                "طول" | "حجم" if args.is_empty() => Value::Number(pairs.borrow().len() as f64),
                                "مفاتيح" if args.is_empty() => {
                                    let keys: Vec<Value> = pairs.borrow().iter().map(|(k, _)| Value::Text(k.clone())).collect();
                                    Value::list(keys)
                                }
                                "قيم" if args.is_empty() => {
                                    let vals: Vec<Value> = pairs.borrow().iter().map(|(_, v)| v.clone()).collect();
                                    Value::list(vals)
                                }
                                "عناصر" if args.is_empty() => {
                                    let entries: Vec<Value> = pairs.borrow().iter().map(|(k, v)| Value::Tuple(vec![Value::Text(k.clone()), v.clone()])).collect();
                                    Value::list(entries)
                                }
                                "يحتوي" if args.len() == 1 => {
                                    let key = match &args[0] {
                                        Value::Text(s) => s.as_str(),
                                        _ => return Err("يحتوي تتطلب نصاً كمفتاح".into()),
                                    };
                                    Value::Bool(pairs.borrow().iter().any(|(k, _)| k == key))
                                }
                                "مسح" if args.is_empty() => {
                                    pairs.borrow_mut().clear();
                                    Value::Map(pairs.clone())
                                }
                                "احصل" if args.len() == 1 || args.len() == 2 => {
                                    let key = match &args[0] {
                                        Value::Text(k) => k.clone(),
                                        _ => return Err("طريقة احصل تتطلب مفتاحاً نصياً".into()),
                                    };
                                    let fallback = if args.len() == 2 { args[1].clone() } else { Value::Null };
                                    match pairs.borrow().iter().find(|(k, _)| k == &key) {
                                        Some((_, v)) => v.clone(),
                                        None => fallback,
                                    }
                                }
                                "احذف" if args.len() == 1 => {
                                    let key = match &args[0] {
                                        Value::Text(k) => k.clone(),
                                        _ => return Err("طريقة احذف في القاموس تتطلب مفتاحاً نصياً".into()),
                                    };
                                    let mut borrowed = pairs.borrow_mut();
                                    match borrowed.iter().position(|(k, _)| k == &key) {
                                        Some(position) => borrowed.remove(position).1,
                                        None => return Err(format!("المفتاح '{}' غير موجود في القاموس", key)),
                                    }
                                }
                                "أضف" | "اضف" | "عيّن" if args.len() == 2 => {
                                    let key = match &args[0] {
                                        Value::Text(k) => k.clone(),
                                        _ => return Err("المفتاح يجب أن يكون نصاً".into()),
                                    };
                                    let mut borrowed = pairs.borrow_mut();
                                    if let Some((_, slot)) = borrowed.iter_mut().find(|(k, _)| k == &key) {
                                        *slot = args[1].clone();
                                    } else {
                                        borrowed.push((key, args[1].clone()));
                                    }
                                    drop(borrowed);
                                    Value::Map(pairs.clone())
                                }
                                "نسخ" if args.is_empty() => {
                                    let copy = pairs.borrow().clone();
                                    Value::map(copy)
                                }
                                "تحتوي" if args.len() == 1 => {
                                    let key = match &args[0] {
                                        Value::Text(k) => k,
                                        _ => return Err("طريقة يحتوي في القاموس تتطلب مفتاحاً نصياً".into()),
                                    };
                                    Value::Bool(pairs.borrow().iter().any(|(k, _)| k == key))
                                }
                                other => return Err(format!("الطريقة '{}' غير مدعومة للقواميس في البايت كود", other)),
                            }
                        }
                        Value::Set(items) => {
                            match name.as_str() {
                                "طول" | "حجم" if args.is_empty() => Value::Number(items.borrow().len() as f64),
                                "أضف" | "اضف" if args.len() == 1 => {
                                    let mut borrowed = items.borrow_mut();
                                    if !borrowed.contains(&args[0]) {
                                        borrowed.push(args[0].clone());
                                    }
                                    Value::Set(items.clone())
                                }
                                "احذف" if args.len() == 1 => {
                                    let mut borrowed = items.borrow_mut();
                                    borrowed.retain(|x| x != &args[0]);
                                    Value::Set(items.clone())
                                }
                                "يحتوي" if args.len() == 1 => {
                                    Value::Bool(items.borrow().contains(&args[0]))
                                }
                                "قائمة" if args.is_empty() => {
                                    Value::list(items.borrow().clone())
                                }
                                "مسح" if args.is_empty() => {
                                    items.borrow_mut().clear();
                                    Value::Set(items.clone())
                                }
                                "نسخ" if args.is_empty() => {
                                    let copy = items.borrow().clone();
                                    Value::set(copy)
                                }
                                "ألحق" | "الحق" if args.len() == 1 => {
                                    let mut borrowed = items.borrow_mut();
                                    if !borrowed.contains(&args[0]) {
                                        borrowed.push(args[0].clone());
                                    }
                                    Value::Set(items.clone())
                                }
                                "تحتوي" if args.len() == 1 => Value::Bool(items.borrow().contains(&args[0])),
                                other => return Err(format!("الطريقة '{}' غير مدعومة للمجموعات في البايت كود", other)),
                            }
                        }
                        Value::Text(text) => {
                            match name.as_str() {
                                "طول" if args.is_empty() => Value::Number(text.chars().count() as f64),
                                "تحتوي" if args.len() == 1 => match &args[0] {
                                    Value::Text(sub) => Value::Bool(text.contains(sub)),
                                    _ => return Err("طريقة تحتوي تتطلب نصاً للبحث".into()),
                                },
                                "تقسيم" if args.len() == 1 => match &args[0] {
                                    Value::Text(delim) => {
                                        let parts: Vec<Value> = text.split(delim).map(|s| Value::Text(s.to_string())).collect();
                                        Value::list(parts)
                                    }
                                    _ => return Err("طريقة تقسيم تتطلب فاصلاً نصياً".into()),
                                },
                                "عكس" if args.is_empty() => Value::Text(text.chars().rev().collect()),
                                "أحرف_كبيرة" if args.is_empty() => Value::Text(text.to_uppercase()),
                                "أحرف_صغيرة" if args.is_empty() => Value::Text(text.to_lowercase()),
                                "استبدل" | "أعد" if args.len() == 2 => match (&args[0], &args[1]) {
                                    (Value::Text(from), Value::Text(to)) => Value::Text(text.replace(from, to)),
                                    _ => return Err("طريقة استبدل تتطلب نصين".into()),
                                },
                                other => return Err(format!("الطريقة '{}' غير مدعومة للنصوص في البايت كود", other)),
                            }
                        }
                        Value::Tuple(items) => {
                            match name.as_str() {
                                "طول" if args.is_empty() => Value::Number(items.len() as f64),
                                "قائمة" if args.is_empty() => Value::list(items.clone()),
                                "حجم" if args.is_empty() => Value::Number(items.len() as f64),
                                "يحتوي" | "تحتوي" if args.len() == 1 => Value::Bool(items.contains(&args[0])),
                                "ابحث" if args.len() == 1 => {
                                    Value::Number(items.iter().position(|x| x == &args[0]).map(|i| i as f64).unwrap_or(-1.0))
                                }
                                other => return Err(format!("الطريقة '{}' غير مدعومة للصفوف في البايت كود", other)),
                            }
                        }
                        Value::Module { name: ref mod_name, .. } => {
                            crate::runtime::call_builtin_for_module(mod_name, name, args)?
                        }
                        Value::Instance { class_name, fields } if class_name == "ملف" => {
                            let path = fields.borrow().iter().find(|(k, _)| k == "مسار").map(|(_, v)| v.clone());
                            let path_str = match path {
                                Some(Value::Text(ref s)) => s.clone(),
                                _ => return Err("ملف غير صالح: لا يوجد مسار".into()),
                            };
                            match name.as_str() {
                                "اقرأ" | "اقرا" | "read" => {
                                    let contents = std::fs::read_to_string(&path_str)
                                        .map_err(|e| format!("فشل قراءة الملف '{}': {}", path_str, e))?;
                                    Value::Text(contents)
                                }
                                "اكتب" | "write" if args.len() == 1 => {
                                    let text = match &args[0] {
                                        Value::Text(s) => s.clone(),
                                        other => other.to_string(),
                                    };
                                    std::fs::write(&path_str, text)
                                        .map_err(|e| format!("فشل الكتابة إلى الملف '{}': {}", path_str, e))?;
                                    Value::Bool(true)
                                }
                                "ألحق" | "الحق" | "append" if args.len() == 1 => {
                                    use std::io::Write;
                                    let text = match &args[0] {
                                        Value::Text(s) => s.clone(),
                                        other => other.to_string(),
                                    };
                                    let mut file = std::fs::OpenOptions::new()
                                        .create(true)
                                        .append(true)
                                        .open(&path_str)
                                        .map_err(|e| format!("فشل فتح الملف للإلحاق '{}': {}", path_str, e))?;
                                    file.write_all(text.as_bytes())
                                        .map_err(|e| format!("فشل الإلحاق بالملف '{}': {}", path_str, e))?;
                                    Value::Bool(true)
                                }
                                "أغلق" | "اغلاق" | "close" => {
                                    if let Some((_, v)) = fields.borrow_mut().iter_mut().find(|(k, _)| k == "مفتوح") {
                                        *v = Value::Bool(false);
                                    }
                                    Value::Null
                                }
                                "ادخل" | "__enter__" => Value::Instance { class_name: class_name.clone(), fields: fields.clone() },
                                "اخرج" | "__exit__" => {
                                    if let Some((_, v)) = fields.borrow_mut().iter_mut().find(|(k, _)| k == "مفتوح") {
                                        *v = Value::Bool(false);
                                    }
                                    Value::Null
                                }
                                other => return Err(format!("الطريقة '{}' غير معروفة لكائن الملف", other)),
                            }
                        }
                        Value::Instance { class_name, fields } => {
                            let mut owner = Some(class_name.clone());
                            let mut found: Option<String> = None;
                            while let Some(current) = owner {
                                let key = format!("{}.{}", current, name);
                                if root.functions.contains_key(&key) { found = Some(key); break; }
                                owner = root.classes.get(&current).and_then(|info| info.parent.clone());
                            }
                            match found {
                                Some(key) => {
                                    if self.frames.len() >= MAX_CALL_DEPTH {
                                        return Err(format!("تجاوز عمق الاستدعاء المسموح ({}) في الطريقة '{}'", MAX_CALL_DEPTH, name));
                                    }
                                    let params = root.function_params.get(&key).cloned().unwrap_or_default();
                                    let mut scope = HashMap::with_capacity(params.len() + 1);
                                    for (index, param) in params.iter().enumerate() {
                                        let value = match args.get(index) {
                                            Some(v) => v.clone(),
                                            None => root.default_for(&key, index),
                                        };
                                        scope.insert(param.clone(), value);
                                    }
                                    let instance = Value::Instance { class_name: class_name.clone(), fields: fields.clone() };
                                    scope.insert("هذا".to_string(), instance);
                                    self.locals.push(scope);
                                    let entry = root.functions[&key];
                                    self.frames.push(Frame { return_ip: ip + 1, instance: None, caller_chunk: chunk_id });
                                    self.next_body_id += 1;
                                    let body_chunk = 1_000_000 + self.next_body_id;
                                    self.run_from(root, root, depth, body_chunk, entry)?;
                                    match self.after_block(chunk_id, &mut ip) {
                                        BlockExit::Resumed => continue,
                                        BlockExit::Unwind => return Ok(()),
                                        BlockExit::Normal => {
                                            self.frames.pop();
                                            self.locals.pop();
                                            self.stack.push(Value::Null);
                                            ip += 1;
                                            continue;
                                        }
                                    }
                                }
                                None => return Err(format!("الطريقة '{}' غير معروفة في الصنف '{}'", name, class_name)),
                            }
                        }
                        _ => return Err("استدعاء الطرق في البايت كود غير مدعوم لهذا النوع".into()),
                    };
                    self.stack.push(res);
                }

                OpCode::MakeClosure(index) => {
                    let mut captured: Vec<(String, Value)> = Vec::new();
                    for scope in &self.locals {
                        for (key, value) in scope.iter() {
                            captured.push((key.clone(), value.clone()));
                        }
                    }
                    let fields = vec![
                        ("فهرس".to_string(), Value::Number(*index as f64)),
                        ("مغلق".to_string(), Value::map(captured)),
                    ];
                    self.stack.push(Value::Instance {
                        class_name: "@دالة".to_string(),
                        fields: std::rc::Rc::new(std::cell::RefCell::new(fields)),
                    });
                }
                OpCode::CallBuiltin(name, arg_count) => {
                    let mut args = Vec::with_capacity(*arg_count);
                    for _ in 0..*arg_count {
                        args.push(self.pop()?);
                    }
                    args.reverse();
                    if let Some(&entry) = root.functions.get(name.as_str()) {
                        self.call_user(root, name, entry, ip + 1, args, chunk_id)?;
                        self.next_body_id += 1;
                        let body_chunk = 1_000_000 + self.next_body_id;
                        self.run_from(root, root, depth, body_chunk, entry)?;
                        match self.after_block(chunk_id, &mut ip) {
                            BlockExit::Resumed => continue,
                            BlockExit::Unwind => return Ok(()),
                            BlockExit::Normal => {
                                self.frames.pop();
                                self.locals.pop();
                                self.stack.push(Value::Null);
                                ip += 1;
                                continue;
                            }
                        }
                    }
                    if let Some(Value::Instance { class_name, fields }) = self.lookup_var(name.as_str()) {
                        if class_name == "@دالة" {
                            let borrowed = fields.borrow();
                            let index = borrowed.iter().find(|(k, _)| k == "فهرس").and_then(|(_, v)| match v {
                                Value::Number(n) => Some(*n as usize),
                                _ => None,
                            });
                            let captured: Vec<(String, Value)> = borrowed
                                .iter()
                                .find(|(k, _)| k == "مغلق")
                                .map(|(_, v)| match v {
                                    Value::Map(pairs) => pairs.borrow().clone(),
                                    _ => Vec::new(),
                                })
                                .unwrap_or_default();
                            drop(borrowed);
                            if let Some(index) = index {
                                let params = root.block_params.get(index).cloned().unwrap_or_default();
                                if args.len() > params.len() {
                                    return Err(format!("الدالة المجهولة تقبل {} وسيطاً على الأكثر، ووصلها {}", params.len(), args.len()));
                                }
                                let value = self.call_closure(root, index, &params, captured, args, chunk_id)?;
                                self.stack.push(value);
                                ip += 1;
                                continue;
                            }
                        }
                    }
                    if let Some(Value::LambdaRef(index)) = self.lookup_var(name.as_str()) {
                        let params = root.block_params.get(index).cloned().unwrap_or_default();
                        if args.len() > params.len() {
                            return Err(format!("الدالة المجهولة تقبل {} وسيطاً على الأكثر، ووصلها {}", params.len(), args.len()));
                        }
                        let stack_depth = self.stack.len();
                        let mut scope = HashMap::with_capacity(params.len());
                        for (position, param) in params.iter().enumerate() {
                            let value = args.get(position).cloned().unwrap_or(Value::Null);
                            scope.insert(param.clone(), value);
                        }
                        self.locals.push(scope);
                        self.frames.push(Frame { return_ip: ip + 1, instance: None, caller_chunk: chunk_id });
                        self.run_block(root, root, index, depth + 1, chunk_id)?;
                        match self.after_block(chunk_id, &mut ip) {
                            BlockExit::Resumed => continue,
                            BlockExit::Unwind => return Ok(()),
                            BlockExit::Normal => {
                                self.frames.pop();
                                self.locals.pop();
                                if self.stack.len() == stack_depth {
                                    self.stack.push(Value::Null);
                                }
                                ip += 1;
                                continue;
                            }
                        }
                    }
                    if root.classes.contains_key(name.as_str()) {
                        let instance = Value::Instance {
                            class_name: name.clone(),
                            fields: std::rc::Rc::new(std::cell::RefCell::new(Vec::new())),
                        };
                        let mut constructor: Option<String> = None;
                        let mut ancestor = Some(name.clone());
                        while let Some(current) = ancestor {
                            for ctor in ["بناء", "إنشاء", "تهيئة"] {
                                let key = format!("{}.{}", current, ctor);
                                if root.functions.contains_key(&key) {
                                    constructor = Some(key);
                                    break;
                                }
                            }
                            if constructor.is_some() { break; }
                            ancestor = root.classes.get(&current).and_then(|info| info.parent.clone());
                        }
                        match constructor {
                            Some(key) => {
                                if self.frames.len() >= MAX_CALL_DEPTH {
                                    return Err(format!("تجاوز عمق الاستدعاء المسموح ({}) في باني الصنف '{}'", MAX_CALL_DEPTH, name));
                                }
                                let params = root.function_params.get(&key).cloned().unwrap_or_default();
                                let mut scope = HashMap::with_capacity(params.len() + 1);
                                for (index, param) in params.iter().enumerate() {
                                    let value = match args.get(index) {
                                        Some(v) => v.clone(),
                                        None => root.default_for(&key, index),
                                    };
                                    scope.insert(param.clone(), value);
                                }
                                scope.insert("هذا".to_string(), instance.clone());
                                self.locals.push(scope);
                                let entry = root.functions[&key];
                                self.frames.push(Frame { return_ip: ip + 1, instance: Some(instance), caller_chunk: chunk_id });
                                self.next_body_id += 1;
                                let body_chunk = 1_000_000 + self.next_body_id;
                                self.run_from(root, root, depth, body_chunk, entry)?;
                                match self.after_block(chunk_id, &mut ip) {
                                    BlockExit::Resumed => continue,
                                    BlockExit::Unwind => return Ok(()),
                                    BlockExit::Normal => {
                                        self.frames.pop();
                                        self.locals.pop();
                                        self.stack.push(Value::Null);
                                        ip += 1;
                                        continue;
                                    }
                                }
                            }
                            None => {
                                self.stack.push(instance);
                                ip += 1;
                                continue;
                            }
                        }
                    }
                    let res = match name.as_str() {
                        "طول" if args.len() == 1 => match &args[0] {
                            Value::List(l) => Value::Number(l.borrow().len() as f64),
                            Value::Text(t) => Value::Number(t.chars().count() as f64),
                            Value::Map(m) => Value::Number(m.borrow().len() as f64),
                            Value::Tuple(t) => Value::Number(t.len() as f64),
                            Value::Set(s) => Value::Number(s.borrow().len() as f64),
                            Value::Instance { fields, .. } => Value::Number(fields.borrow().len() as f64),
                            _ => return Err("طول تتطلب قائمة أو نصاً أو قاموساً أو كائناً".into()),
                        },
                        "نوع" if args.len() == 1 => match &args[0] {
                            Value::LambdaRef(_) => Value::Text("دالة".into()),
                            Value::Instance { class_name, .. } if class_name == "@دالة" => Value::Text("دالة".into()),
                            Value::Number(_) => Value::Text("رقم".into()),
                            Value::Text(_) => Value::Text("نص".into()),
                            Value::Bool(_) => Value::Text("منطقي".into()),
                            Value::List(_) => Value::Text("قائمة".into()),
                            Value::Map(_) => Value::Text("قاموس".into()),
                            Value::Tuple(_) => Value::Text("صف".into()),
                            Value::Set(_) => Value::Text("مجموعة".into()),
                            Value::Null => Value::Text("لاشيء".into()),
                            Value::Instance { class_name, .. } => Value::Text(class_name.clone()),
                            Value::Lambda { .. } => Value::Text("دالة".into()),
                            Value::Module { .. } => Value::Text("وحدة".into()),
                        },
                        "مجموع" if args.len() == 1 => match &args[0] {
                            Value::List(items) => {
                                let mut sum = 0.0;
                                for item in items.borrow().iter() {
                                    match item {
                                        Value::Number(n) => sum += *n,
                                        _ => return Err("مجموع تتطلب قائمة من الأرقام فقط".into()),
                                    }
                                }
                                Value::Number(sum)
                            }
                            _ => return Err("مجموع تتطلب قائمة".into()),
                        },
                        "متوسط" if args.len() == 1 => match &args[0] {
                            Value::List(items) => {
                                let borrowed = items.borrow();
                                if borrowed.is_empty() {
                                    return Err("متوسط تتطلب قائمة غير فارغة".into());
                                }
                                let mut sum = 0.0;
                                for item in borrowed.iter() {
                                    match item {
                                        Value::Number(n) => sum += *n,
                                        _ => return Err("متوسط تتطلب قائمة من الأرقام فقط".into()),
                                    }
                                }
                                Value::Number(sum / (borrowed.len() as f64))
                            }
                            _ => return Err("متوسط تتطلب قائمة".into()),
                        },
                        "مفاتيح" if args.len() == 1 => match &args[0] {
                            Value::Map(m) => Value::list(m.borrow().iter().map(|(k, _)| Value::Text(k.clone())).collect()),
                            _ => return Err("مفاتيح تتطلب قاموساً".into()),
                        },
                        "قيم" if args.len() == 1 => match &args[0] {
                            Value::Map(m) => Value::list(m.borrow().iter().map(|(_, v)| v.clone()).collect()),
                            _ => return Err("قيم تتطلب قاموساً".into()),
                        },
                        "أعلى" | "اعلى" if args.len() == 2 => match (&args[0], &args[1]) {
                            (Value::Number(a), Value::Number(b)) => Value::Number(a.max(*b)),
                            _ => return Err("أعلى تتطلب رقمين".into()),
                        },
                        "أدنى" | "ادنى" if args.len() == 2 => match (&args[0], &args[1]) {
                            (Value::Number(a), Value::Number(b)) => Value::Number(a.min(*b)),
                            _ => return Err("أدنى تتطلب رقمين".into()),
                        },
                        "عكس" | "اعكس" if args.len() == 1 => match &args[0] {
                            Value::List(l) => {
                                let mut rev = l.borrow().clone();
                                rev.reverse();
                                Value::list(rev)
                            }
                            Value::Text(t) => Value::Text(t.chars().rev().collect()),
                            _ => return Err("عكس تتطلب قائمة أو نصاً".into()),
                        },
                        "فرز" if args.len() == 1 => match &args[0] {
                            Value::List(items) => {
                                let mut sorted = items.borrow().clone();
                                sorted.sort_by(|a, b| match (a, b) {
                                    (Value::Number(x), Value::Number(y)) => x.partial_cmp(y).unwrap_or(std::cmp::Ordering::Equal),
                                    (Value::Text(x), Value::Text(y)) => x.cmp(y),
                                    _ => std::cmp::Ordering::Equal,
                                });
                                Value::list(sorted)
                            }
                            _ => return Err("فرز تتطلب قائمة".into()),
                        },
                        "تحليل_json" if args.len() == 1 => match &args[0] {
                            Value::Text(raw) => crate::json::parse_json(raw)?,
                            _ => return Err("تحليل_json تتطلب نصاً".into()),
                        },
                        "ترميز_json" if args.len() == 1 => {
                            Value::Text(crate::json::to_json_string(&args[0])?)
                        }
                        other => {
                            let canonical = crate::diagnostics::pure_arabic_to_canonical(other).unwrap_or(other);
                            // نُبقي خطأ الدالة المدمجة نفسه بدل استبداله برسالة "غير معرّفة"،
                            // حتى يظهر السبب الحقيقي (عدد وسائط أو نوع خاطئ).
                            match crate::runtime::call_builtin(canonical, args.clone()) {
                                Ok(val) => val,
                                Err(first) => match crate::runtime::call_builtin_for_module("", canonical, args) {
                                    Ok(val) => val,
                                    Err(_) => return Err(first),
                                },
                            }
                        }
                    };
                    self.stack.push(res);
                }

                OpCode::Throw => {
                    let value = self.pop()?;
                    return Err(value.to_string());
                }
                OpCode::RunBlock(index) => {
                    self.run_block(chunk, root, *index, depth + 1, chunk_id)?;
                    match self.after_block(chunk_id, &mut ip) {
                        BlockExit::Resumed => continue,
                        BlockExit::Unwind => return Ok(()),
                        BlockExit::Normal => {}
                    }
                }
                OpCode::BreakSignal => {
                    self.loop_signal = Some(LoopSignal::Break);
                    return Ok(());
                }
                OpCode::ContinueSignal => {
                    self.loop_signal = Some(LoopSignal::Continue);
                    return Ok(());
                }
                OpCode::LoopSignalJump(start, end) => {
                    match self.loop_signal.take() {
                        Some(LoopSignal::Break) => {
                            ip = *end;
                            continue;
                        }
                        Some(LoopSignal::Continue) => {
                            ip = *start;
                            continue;
                        }
                        None => {}
                    }
                }
                OpCode::TryCatch(try_idx, catch_idx, fin_idx, catch_var) => {
                    let mut pending: Option<String> = None;
                    let frames_mark = self.frames.len();
                    let locals_mark = self.locals.len();
                    match self.run_block(chunk, root, *try_idx, depth + 1, chunk_id) {
                        Ok(()) => {}
                        Err(error) => {
                            self.frames.truncate(frames_mark);
                            self.locals.truncate(locals_mark);
                            self.pending_return = None;
                            if self.loop_signal.is_some() {
                                pending = Some(error);
                            } else {
                                match catch_idx {
                                    Some(index) => {
                                        if let Some(name) = catch_var {
                                            self.define_var(name, Value::Text(error));
                                        }
                                        if let Err(inner) = self.run_block(chunk, root, *index, depth + 1, chunk_id) {
                                            pending = Some(inner);
                                        }
                                    }
                                    None => pending = Some(error),
                                }
                            }
                        }
                    }
                    if let Some(index) = fin_idx {
                        if let Err(inner) = self.run_block(chunk, root, *index, depth + 1, chunk_id) {
                            pending = Some(inner);
                        }
                    }
                    if let Some(error) = pending {
                        return Err(error);
                    }
                    match self.after_block(chunk_id, &mut ip) {
                        BlockExit::Resumed => continue,
                        BlockExit::Unwind => return Ok(()),
                        BlockExit::Normal => {}
                    }
                }
                OpCode::Print => {
                    let val = self.pop()?;
                    self.output.push(val.to_string());
                }
                OpCode::Pop => {
                    let _ = self.pop()?;
                }
                OpCode::Return => {
                    let val = self.stack.pop().unwrap_or(Value::Null);
                    match self.frames.last() {
                        Some(frame) if frame.caller_chunk == chunk_id => {
                            let frame = self.frames.pop().unwrap();
                            self.locals.pop();
                            ip = frame.return_ip;
                            self.stack.push(frame.instance.unwrap_or(val));
                            continue;
                        }
                        Some(_) => {
                            // العودة تخص كتلة أعلى: نرفعها وننهي هذه الكتلة
                            self.pending_return = Some(val);
                            return Ok(());
                        }
                        None => {
                            if depth == 0 {
                                break;
                            }
                            self.pending_return = Some(val);
                            return Ok(());
                        }
                    }
                }
            }
            ip += 1;
        }

        Ok(())
    }

    /// ينفّذ كتلة فرعية محفوظة في الكتلة الأم.
    fn run_block(&mut self, owner: &Chunk, root: &Chunk, index: usize, depth: usize, _caller_chunk: usize) -> Result<(), String> {
        let block = owner.blocks[index].clone();
        self.next_block_id += 1;
        let block_id = 2_000_000 + self.next_block_id;
        self.run(&block, root, depth, block_id)
    }

    /// بعد تنفيذ كتلة فرعية: هل هناك عودة معلّقة تخص هذه الكتلة أو كتلة أعلى؟
    fn after_block(&mut self, chunk_id: usize, ip: &mut usize) -> BlockExit {
        if self.pending_return.is_none() {
            return BlockExit::Normal;
        }
        if let Some(frame) = self.frames.last() {
            if frame.caller_chunk == chunk_id {
                let frame = self.frames.pop().unwrap();
                self.locals.pop();
                let value = self.pending_return.take().unwrap_or(Value::Null);
                *ip = frame.return_ip;
                self.stack.push(frame.instance.unwrap_or(value));
                return BlockExit::Resumed;
            }
        }
        BlockExit::Unwind
    }

    /// يجهّز إطار استدعاء لدالة معرّفة في البرنامج: يربط الوسائط بأسمائها
    /// بعد حفظ قيمها السابقة، حتى تعمل الاستدعاءات المتداخلة والتكرار الذاتي.
    fn call_user(&mut self, chunk: &Chunk, name: &str, _entry: usize, return_ip: usize, args: Vec<Value>, chunk_id: usize) -> Result<(), String> {
        if self.frames.len() >= MAX_CALL_DEPTH {
            return Err(format!("تجاوز عمق الاستدعاء المسموح ({}) في الدالة '{}'", MAX_CALL_DEPTH, name));
        }
        let params = chunk.function_params.get(name).cloned().unwrap_or_default();
        let vararg = chunk.function_varargs.get(name).cloned().flatten();
        if vararg.is_none() && args.len() > params.len() {
            return Err(format!("الدالة '{}' تقبل {} وسيطاً على الأكثر، ووصلها {}", name, params.len(), args.len()));
        }
        let mut scope = HashMap::with_capacity(params.len() + 1);
        for (index, param) in params.iter().enumerate() {
            let value = match args.get(index) {
                Some(v) => v.clone(),
                None => chunk.default_for(name, index),
            };
            scope.insert(param.clone(), value);
        }
        if let Some(vararg_name) = vararg {
            let rest: Vec<Value> = args.iter().skip(params.len()).cloned().collect();
            scope.insert(vararg_name, Value::list(rest));
        }
        self.locals.push(scope);
        self.frames.push(Frame { return_ip, instance: None, caller_chunk: chunk_id });
        Ok(())
    }

    /// ينفّذ دالة مجهولة محفوظة في الكتلة الأم ويعيد قيمتها
    fn call_lambda_value(&mut self, root: &Chunk, index: usize, params: &[String], args: Vec<Value>, chunk_id: usize) -> Result<Value, String> {
        if args.len() > params.len() {
            return Err(format!("الدالة المجهولة تقبل {} وسيطاً على الأكثر، ووصلها {}", params.len(), args.len()));
        }
        if self.frames.len() >= MAX_CALL_DEPTH {
            return Err(format!("تجاوز عمق الاستدعاء المسموح ({}) في دالة مجهولة", MAX_CALL_DEPTH));
        }
        let mut scope = HashMap::with_capacity(params.len());
        for (position, param) in params.iter().enumerate() {
            scope.insert(param.clone(), args.get(position).cloned().unwrap_or(Value::Null));
        }
        self.locals.push(scope);
        self.frames.push(Frame { return_ip: usize::MAX, instance: None, caller_chunk: chunk_id });
        let result = self.run_block(root, root, index, 0, chunk_id);
        self.frames.pop();
        self.locals.pop();
        result?;
        Ok(self.pending_return.take().unwrap_or(Value::Null))
    }

    /// ينفّذ دالة مغلقة: يبدأ بمتغيراتها الملتقطة ثم وسائطها
    fn call_closure(&mut self, root: &Chunk, index: usize, params: &[String], captured: Vec<(String, Value)>, args: Vec<Value>, chunk_id: usize) -> Result<Value, String> {
        if self.frames.len() >= MAX_CALL_DEPTH {
            return Err(format!("تجاوز عمق الاستدعاء المسموح ({}) في دالة مغلقة", MAX_CALL_DEPTH));
        }
        let mut scope: HashMap<String, Value> = HashMap::with_capacity(captured.len() + params.len());
        for (key, value) in captured {
            scope.insert(key, value);
        }
        for (position, param) in params.iter().enumerate() {
            scope.insert(param.clone(), args.get(position).cloned().unwrap_or(Value::Null));
        }
        self.locals.push(scope);
        self.frames.push(Frame { return_ip: usize::MAX, instance: None, caller_chunk: chunk_id });
        let result = self.run_block(root, root, index, 0, chunk_id);
        self.frames.pop();
        self.locals.pop();
        result?;
        Ok(self.pending_return.take().unwrap_or(Value::Null))
    }

    /// يقرأ متغيراً من النطاق المحلي الأعمق إلى العام
    fn lookup_var(&self, name: &str) -> Option<Value> {
        for scope in self.locals.iter().rev() {
            if let Some(value) = scope.get(name) {
                return Some(value.clone());
            }
        }
        self.globals.get(name).cloned()
    }

    /// يعرّف متغيراً جديداً في النطاق الحالي (محلي داخل الدوال، عام في الأعلى)
    fn define_var(&mut self, name: &str, value: Value) {
        match self.locals.last_mut() {
            Some(scope) => {
                scope.insert(name.to_string(), value);
            }
            None => {
                self.globals.insert(name.to_string(), value);
            }
        }
    }

    /// يسند إلى متغير موجود في أقرب نطاق يحتويه
    fn assign_var(&mut self, name: &str, value: Value) -> bool {
        for scope in self.locals.iter_mut().rev() {
            if let Some(slot) = scope.get_mut(name) {
                *slot = value;
                return true;
            }
        }
        if let Some(slot) = self.globals.get_mut(name) {
            *slot = value;
            return true;
        }
        false
    }

    fn pop(&mut self) -> Result<Value, String> {
        self.stack.pop().ok_or_else(|| "مكدس الآلة الافتراضية فارغ".to_string())
    }

    fn peek(&self) -> Result<&Value, String> {
        self.stack.last().ok_or_else(|| "مكدس الآلة الافتراضية فارغ".to_string())
    }

    fn pop_number(&mut self, op_name: &str) -> Result<f64, String> {
        match self.pop()? {
            Value::Number(n) => Ok(n),
            _ => Err(format!("عملية {} تتطلب قيمة عددية", op_name)),
        }
    }
}

struct LoopInfo {
    start_ip: usize,
    break_jumps: Vec<usize>,
}

/// اسم نوع القيمة كما يظهر في رسائل الخطأ
fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Number(_) => "رقم",
        Value::Text(_) => "نص",
        Value::Bool(_) => "منطقي",
        Value::Null => "لاشيء",
        Value::List(_) => "قائمة",
        Value::Map(_) => "قاموس",
        Value::Tuple(_) => "صف",
        Value::Set(_) => "مجموعة",
        Value::Instance { .. } => "كائن",
        Value::Lambda { .. } | Value::LambdaRef(_) => "دالة",
        Value::Instance { class_name, .. } if class_name == "@دالة" => "دالة",
        Value::Module { .. } => "وحدة",
    }
}

/// الثوابت المدمجة التي تُقرأ كمتغيرات عامة في اللغة (ط وهـ)
fn builtin_constant(name: &str) -> Option<Value> {
    match name {
        "ط" | "قيمة_ط" => Some(Value::Number(std::f64::consts::PI)),
        "هـ" | "قيمة_هـ" => Some(Value::Number(std::f64::consts::E)),
        _ => None,
    }
}

/// قيمة افتراضية يمكن حسابها وقت الترجمة (ثابت حرفي أو سالب ثابت)
fn literal_default(expr: &Expr) -> Option<Value> {
    let mut current = expr;
    while let Expr::Spanned(inner, _, _) = current {
        current = inner;
    }
    match current {
        Expr::Number(n) => Some(Value::Number(*n)),
        Expr::Text(t) => Some(Value::Text(t.clone())),
        Expr::Bool(b) => Some(Value::Bool(*b)),
        Expr::Null => Some(Value::Null),
        Expr::Unary(op, inner) => match (op, inner.as_ref()) {
            (Op::Negate, Expr::Number(n)) => Some(Value::Number(-*n)),
            _ => None,
        },
        Expr::List(items) => {
            let mut values = Vec::with_capacity(items.len());
            for item in items {
                values.push(literal_default(item)?);
            }
            Some(Value::list(values))
        }
        Expr::Map(pairs) => {
            let mut values = Vec::with_capacity(pairs.len());
            for (key, item) in pairs {
                values.push((key.clone(), literal_default(item)?));
            }
            Some(Value::map(values))
        }
        _ => None,
    }
}

/// نسخة جديدة من قيمة افتراضية حتى لا تتشارك الاستدعاءات نفس القائمة أو القاموس
pub(crate) fn fresh_copy(value: &Value) -> Value {
    match value {
        Value::List(items) => Value::list(items.borrow().iter().map(fresh_copy).collect()),
        Value::Map(pairs) => Value::map(pairs.borrow().iter().map(|(k, v)| (k.clone(), fresh_copy(v))).collect()),
        Value::Set(items) => Value::set(items.borrow().iter().map(fresh_copy).collect()),
        Value::Tuple(items) => Value::Tuple(items.iter().map(fresh_copy).collect()),
        other => other.clone(),
    }
}

/// مترجم يحول شجرة بناء التعليمات (AST) إلى بايت كود للآلة الافتراضية
pub struct Compiler {
    chunk: Chunk,
    loop_stack: Vec<LoopInfo>,
    /// مجلد الأساس لحل الاستيرادات النسبية
    base_dir: Option<std::path::PathBuf>,
    /// هل نترجم كتلة فرعية الآن؟ (توقف و تابع يصيران إشارة تُستهلك في الكتلة الأم)
    in_nested_block: bool,
    /// عمق أجسام الدوال: داخل دالة تُعرَّف المتغيرات محلياً لا عامة
    fn_depth: usize,
}

impl Compiler {
    pub fn compile(statements: &[Stmt], base_dir: Option<std::path::PathBuf>) -> Result<Chunk, String> {
        let mut compiler = Self {
            chunk: Chunk::new(),
            loop_stack: Vec::new(),
            fn_depth: 0,
            base_dir,
            in_nested_block: false,
        };
        for stmt in statements {
            compiler.compile_stmt(stmt)?;
        }
        compiler.chunk.emit(OpCode::Return, 0);
        Ok(compiler.chunk)
    }

    /// بعد كتلة داخلية: يستدعي الحلقة المحيطة إن وصلت إشارة توقف أو متابعة
    fn emit_loop_signal_consumer(&mut self) {
        if let Some(info) = self.loop_stack.last() {
            let start = info.start_ip;
            let placeholder = self.chunk.emit(OpCode::LoopSignalJump(start, 0), 0);
            if let Some(info) = self.loop_stack.last_mut() {
                info.break_jumps.push(placeholder);
            }
        }
    }

    /// يعرّف متغيراً في النطاق المناسب: محلي داخل جسم دالة، عام في المستوى الأعلى
    fn emit_define(&mut self, name: &str) {
        if self.fn_depth > 0 {
            self.chunk.emit(OpCode::DefineLocal(name.to_string()), 0);
        } else {
            self.chunk.emit(OpCode::DefineGlobal(name.to_string()), 0);
        }
    }

    fn compile_stmt(&mut self, stmt: &Stmt) -> Result<(), String> {
        match stmt {
            Stmt::Spanned(inner, _, _) => return self.compile_stmt(inner),
            Stmt::Let(name, expr) => {
                self.compile_expr(expr)?;
                self.emit_define(name);
            }
            Stmt::LetUnpack(names, expr) => {
                self.compile_expr(expr)?;
                self.chunk.emit(OpCode::UnpackDefine(names.clone()), 0);
            }
            Stmt::Print(expr) => {
                self.compile_expr(expr)?;
                self.chunk.emit(OpCode::Print, 0);
            }
            Stmt::Expr(expr) => {
                if let Expr::AssignUnpack(names, target_expr) = expr.unwrap_spanned() {
                    self.compile_expr(target_expr)?;
                    self.chunk.emit(OpCode::UnpackAssign(names.clone()), 0);
                } else {
                    self.compile_expr(expr)?;
                    self.chunk.emit(OpCode::Pop, 0);
                }
            }
            Stmt::Block(stmts) => {
                for s in stmts {
                    self.compile_stmt(s)?;
                }
            }
            Stmt::If(condition, yes_body, no_body) => {
                self.compile_expr(condition)?;
                let jump_false = self.chunk.emit(OpCode::JumpIfFalse(0), 0);

                for s in yes_body {
                    self.compile_stmt(s)?;
                }

                if let Some(no_stmts) = no_body {
                    let jump_end = self.chunk.emit(OpCode::Jump(0), 0);
                    let target_else = self.chunk.instructions.len();
                    self.chunk.patch_jump(jump_false, target_else);

                    for s in no_stmts {
                        self.compile_stmt(s)?;
                    }
                    let target_end = self.chunk.instructions.len();
                    self.chunk.patch_jump(jump_end, target_end);
                } else {
                    let target = self.chunk.instructions.len();
                    self.chunk.patch_jump(jump_false, target);
                }
            }
            Stmt::While(condition, body) => {
                let loop_start = self.chunk.instructions.len();
                self.compile_expr(condition)?;
                let jump_out = self.chunk.emit(OpCode::JumpIfFalse(0), 0);

                self.loop_stack.push(LoopInfo { start_ip: loop_start, break_jumps: Vec::new() });
                for s in body {
                    self.compile_stmt(s)?;
                }
                let loop_info = self.loop_stack.pop().unwrap();

                self.chunk.emit(OpCode::Jump(loop_start), 0);
                let loop_end = self.chunk.instructions.len();
                self.chunk.patch_jump(jump_out, loop_end);
                for brk in loop_info.break_jumps {
                    self.chunk.patch_jump(brk, loop_end);
                }
            }
            Stmt::ForEach(name, iterable, body) => {
                self.compile_expr(iterable)?;
                self.chunk.emit(OpCode::IterInit, 0);
                let loop_start = self.chunk.instructions.len();
                let iter_next = self.chunk.emit(OpCode::IterNext(name.clone(), 0), 0);

                self.loop_stack.push(LoopInfo { start_ip: loop_start, break_jumps: Vec::new() });
                for s in body {
                    self.compile_stmt(s)?;
                }
                let loop_info = self.loop_stack.pop().unwrap();

                self.chunk.emit(OpCode::Jump(loop_start), 0);
                let loop_end = self.chunk.instructions.len();
                self.chunk.patch_jump(iter_next, loop_end);
                self.chunk.emit(OpCode::IterPop, 0);
                for brk in loop_info.break_jumps {
                    self.chunk.patch_jump(brk, loop_end);
                }
            }
            Stmt::ForEachUnpack(names, iterable, body) => {
                self.compile_expr(iterable)?;
                self.chunk.emit(OpCode::IterInit, 0);
                let loop_start = self.chunk.instructions.len();
                let temp_var = format!("__تفكيك_تكرار_{}__", self.chunk.instructions.len());
                let iter_next = self.chunk.emit(OpCode::IterNext(temp_var.clone(), 0), 0);
                self.chunk.emit(OpCode::GetGlobal(temp_var), 0);
                self.chunk.emit(OpCode::UnpackDefine(names.clone()), 0);

                self.loop_stack.push(LoopInfo { start_ip: loop_start, break_jumps: Vec::new() });
                for s in body {
                    self.compile_stmt(s)?;
                }
                let loop_info = self.loop_stack.pop().unwrap();

                self.chunk.emit(OpCode::Jump(loop_start), 0);
                let loop_end = self.chunk.instructions.len();
                self.chunk.patch_jump(iter_next, loop_end);
                self.chunk.emit(OpCode::IterPop, 0);
                for brk in loop_info.break_jumps {
                    self.chunk.patch_jump(brk, loop_end);
                }
            }
            Stmt::Break => {
                if let Some(info) = self.loop_stack.last_mut() {
                    let jmp = self.chunk.emit(OpCode::Jump(0), 0);
                    info.break_jumps.push(jmp);
                } else if self.in_nested_block {
                    // توقف داخل كتلة فرعية: إشارة تستهلكها الحلقة في الكتلة الأم
                    self.chunk.emit(OpCode::BreakSignal, 0);
                } else {
                    return Err("أمر 'توقف' (break) مسموح به فقط داخل حلقات التكرار".into());
                }
            }
            Stmt::Continue => {
                if let Some(info) = self.loop_stack.last() {
                    self.chunk.emit(OpCode::Jump(info.start_ip), 0);
                } else if self.in_nested_block {
                    self.chunk.emit(OpCode::ContinueSignal, 0);
                } else {
                    return Err("أمر 'تابع' (continue) مسموح به فقط داخل حلقات التكرار".into());
                }
            }
            Stmt::Throw(expr) => {
                self.compile_expr(expr)?;
                self.chunk.emit(OpCode::Throw, 0);
            }
            Stmt::Return(maybe_expr) => {
                if let Some(e) = maybe_expr {
                    self.compile_expr(e)?;
                } else {
                    self.chunk.emit(OpCode::Null, 0);
                }
                self.chunk.emit(OpCode::Return, 0);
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
                let mut initial_exports = Vec::new();
                let norm = crate::diagnostics::normalize_arabic(module);
                if matches!(norm.as_str(), "رياضيات" | "math") {
                    initial_exports.push(("ط".to_string(), Value::Number(std::f64::consts::PI)));
                    initial_exports.push(("قيمة_ط".to_string(), Value::Number(std::f64::consts::PI)));
                    initial_exports.push(("هـ".to_string(), Value::Number(std::f64::consts::E)));
                    initial_exports.push(("قيمة_هـ".to_string(), Value::Number(std::f64::consts::E)));
                }
                let mod_val = Value::Module {
                    name: module.clone(),
                    exports: std::rc::Rc::new(std::cell::RefCell::new(initial_exports)),
                };
                let idx = self.chunk.add_constant(mod_val);
                self.chunk.emit(OpCode::Constant(idx), 0);
                self.chunk.emit(OpCode::DefineGlobal(target_name), 0);
            }
            Stmt::FromImport { module, items } => {
                let norm = crate::diagnostics::normalize_arabic(module);
                if matches!(norm.as_str(), "رياضيات" | "math") {
                    for item in items {
                        if item == "ط" || item == "قيمة_ط" {
                            let idx = self.chunk.add_constant(Value::Number(std::f64::consts::PI));
                            self.chunk.emit(OpCode::Constant(idx), 0);
                            self.chunk.emit(OpCode::DefineGlobal(item.clone()), 0);
                        } else if item == "هـ" || item == "قيمة_هـ" {
                            let idx = self.chunk.add_constant(Value::Number(std::f64::consts::E));
                            self.chunk.emit(OpCode::Constant(idx), 0);
                            self.chunk.emit(OpCode::DefineGlobal(item.clone()), 0);
                        }
                    }
                }
            }
            Stmt::Match { target, cases, default_case } => {
                let match_var = format!("__هدف_مطابقة_{}__", self.chunk.instructions.len());
                self.compile_expr(target)?;
                self.emit_define(&match_var);
                let mut end_jumps = Vec::new();
                for (case_expr, case_body) in cases {
                    self.chunk.emit(OpCode::GetGlobal(match_var.clone()), 0);
                    self.compile_expr(case_expr)?;
                    self.chunk.emit(OpCode::Equal, 0);
                    let skip_case = self.chunk.emit(OpCode::JumpIfFalse(0), 0);
                    for s in case_body {
                        self.compile_stmt(s)?;
                    }
                    let done_jmp = self.chunk.emit(OpCode::Jump(0), 0);
                    end_jumps.push(done_jmp);
                    let next_case_ip = self.chunk.instructions.len();
                    self.chunk.patch_jump(skip_case, next_case_ip);
                }
                if let Some(def_stmts) = default_case {
                    for s in def_stmts {
                        self.compile_stmt(s)?;
                    }
                }
                let match_end = self.chunk.instructions.len();
                for j in end_jumps {
                    self.chunk.patch_jump(j, match_end);
                }
            }
            Stmt::Class(class_def) => {
                let mut method_names = Vec::new();
                for method in &class_def.methods {
                    let key = format!("{}.{}", class_def.name, method.name);
                    let skip = self.chunk.emit(OpCode::Jump(0), 0);
                    let entry = self.chunk.instructions.len();
                    self.chunk.functions.insert(key.clone(), entry);
                    self.chunk.function_params.insert(key.clone(), method.params.clone());
                    self.chunk.function_varargs.insert(key.clone(), method.vararg.clone());
                    self.chunk.function_defaults.insert(key.clone(), method.defaults.iter().map(|d| d.as_ref().and_then(literal_default)).collect());
                    self.fn_depth += 1;
                    let body_result = (|| -> Result<(), String> {
                        for statement in &method.body {
                            self.compile_stmt(statement)?;
                        }
                        Ok(())
                    })();
                    self.fn_depth -= 1;
                    body_result?;
                    self.chunk.emit(OpCode::Null, 0);
                    self.chunk.emit(OpCode::Return, 0);
                    let after = self.chunk.instructions.len();
                    self.chunk.patch_jump(skip, after);
                    method_names.push(method.name.clone());
                }
                self.chunk.classes.insert(class_def.name.clone(), crate::bytecode::ClassInfo {
                    parent: class_def.parent.clone(),
                    methods: method_names,
                });
            }
            Stmt::Function(function) => {
                // نتخطى جسم الدالة أثناء التنفيذ العادي، ونسجّل نقطة دخولها
                let skip = self.chunk.emit(OpCode::Jump(0), 0);
                let entry = self.chunk.instructions.len();
                self.chunk.functions.insert(function.name.clone(), entry);
                self.chunk.function_params.insert(function.name.clone(), function.params.clone());
                self.chunk.function_varargs.insert(function.name.clone(), function.vararg.clone());
                self.chunk.function_defaults.insert(function.name.clone(), function.defaults.iter().map(|d| d.as_ref().and_then(literal_default)).collect());
                self.fn_depth += 1;
                let body_result = (|| -> Result<(), String> {
                    for statement in &function.body {
                        self.compile_stmt(statement)?;
                    }
                    Ok(())
                })();
                self.fn_depth -= 1;
                body_result?;
                self.chunk.emit(OpCode::Null, 0);
                self.chunk.emit(OpCode::Return, 0);
                let after = self.chunk.instructions.len();
                self.chunk.patch_jump(skip, after);
            }
            Stmt::With { expr, alias, body } => {
                self.compile_expr(expr)?;
                let temp = format!("__مع__{}__", self.chunk.instructions.len());
                self.emit_define(&temp);
                if let Some(name) = alias {
                    self.chunk.emit(OpCode::GetGlobal(temp.clone()), 0);
                    self.emit_define(name);
                }
                let index = self.compile_sub(body)?;
                self.chunk.emit(OpCode::RunBlock(index), 0);
                self.emit_loop_signal_consumer();
            }
            Stmt::TryCatch { try_body, catch_var, catch_body, finally_body } => {
                let try_idx = self.compile_sub(try_body)?;
                let catch_idx = if catch_body.is_empty() { None } else { Some(self.compile_sub(catch_body)?) };
                let fin_idx = match finally_body {
                    Some(body) if !body.is_empty() => Some(self.compile_sub(body)?),
                    _ => None,
                };
                self.chunk.emit(OpCode::TryCatch(try_idx, catch_idx, fin_idx, catch_var.clone()), 0);
                self.emit_loop_signal_consumer();
            }
            Stmt::Import(name) => {
                // نضيف تعريفات الوحدة إلى نفس الكتلة: وحدات مدمجة من المصدر، أو ملف مصدري.
                let statements = match crate::modules::resolve_builtin_module(name) {
                    Some(builtin_source) => {
                        let tokens = crate::lexer::tokenize(builtin_source)?;
                        crate::parser::parse(tokens)?
                    }
                    None => {
                        let requested = std::path::Path::new(name);
                        let resolved = if requested.is_absolute() || requested.exists() {
                            requested.to_path_buf()
                        } else if let Some(base) = &self.base_dir {
                            base.join(requested)
                        } else {
                            requested.to_path_buf()
                        };
                        crate::modules::load_file(&resolved)?
                    }
                };
                for statement in &statements {
                    // نتخطى فقط الاستيراد المصدري المتداخل (حماية من الدوران)،
                    // أما استيراد الوحدات المدمجة داخلها فمطلوب لتصل ثوابتها.
                    if matches!(statement.unwrap_spanned(), Stmt::Import(_)) {
                        continue;
                    }
                    self.compile_stmt(statement)?;
                }
            }
            _ => return Err(format!("الجملة غير مدعومة بعد في محرك البايت كود: {:?}", stmt)),
        }
        Ok(())
    }

    /// يجمّع قائمة جمل في كتلة فرعية ويحفظها في الكتلة الحالية، ويعيد فهرسها.
    fn compile_sub(&mut self, statements: &[Stmt]) -> Result<usize, String> {
        self.compile_sub_with_params(statements, Vec::new())
    }

    fn compile_sub_with_params(&mut self, statements: &[Stmt], params: Vec<String>) -> Result<usize, String> {
        let outer = std::mem::take(&mut self.chunk);
        self.chunk = Chunk::new();
        let outer_loops = std::mem::take(&mut self.loop_stack);
        let outer_nested = std::mem::replace(&mut self.in_nested_block, true);
        let mut outcome = Ok(());
        for statement in statements {
            if let Err(error) = self.compile_stmt(statement) {
                outcome = Err(error);
                break;
            }
        }
        self.loop_stack = outer_loops;
        self.in_nested_block = outer_nested;
        let inner = std::mem::replace(&mut self.chunk, outer);
        outcome?;
        self.chunk.blocks.push(inner);
        self.chunk.block_params.push(params);
        Ok(self.chunk.blocks.len() - 1)
    }

    fn compile_expr(&mut self, expr: &Expr) -> Result<(), String> {
        match expr {
            Expr::Spanned(inner, _, _) => return self.compile_expr(inner),
            Expr::Number(n) => {
                let idx = self.chunk.add_constant(Value::Number(*n));
                self.chunk.emit(OpCode::Constant(idx), 0);
            }
            Expr::Text(t) => {
                let idx = self.chunk.add_constant(Value::Text(t.clone()));
                self.chunk.emit(OpCode::Constant(idx), 0);
            }
            Expr::Bool(true) => { self.chunk.emit(OpCode::True, 0); }
            Expr::Bool(false) => { self.chunk.emit(OpCode::False, 0); }
            Expr::Null => { self.chunk.emit(OpCode::Null, 0); }
            Expr::Variable(name) => {
                self.chunk.emit(OpCode::GetGlobal(name.clone()), 0);
            }
            Expr::Assign(name, val) => {
                self.compile_expr(val)?;
                self.chunk.emit(OpCode::SetGlobal(name.clone()), 0);
            }
            Expr::Binary(left, op, right) => {
                // و / أو: تقييم قصير الدائرة، فلا نقيّم الطرف الثاني إلا عند الحاجة
                if matches!(op, Op::And | Op::Or) {
                    self.compile_expr(left)?;
                    let check_right = self.chunk.emit(OpCode::JumpIfFalse(0), 0);
                    if matches!(op, Op::Or) {
                        self.chunk.emit(OpCode::True, 0);
                        let end = self.chunk.emit(OpCode::Jump(0), 0);
                        let right_start = self.chunk.instructions.len();
                        self.chunk.patch_jump(check_right, right_start);
                        self.compile_expr(right)?;
                        let after = self.chunk.instructions.len();
                        self.chunk.patch_jump(end, after);
                    } else {
                        self.compile_expr(right)?;
                        let end = self.chunk.emit(OpCode::Jump(0), 0);
                        let false_start = self.chunk.instructions.len();
                        self.chunk.patch_jump(check_right, false_start);
                        self.chunk.emit(OpCode::False, 0);
                        let after = self.chunk.instructions.len();
                        self.chunk.patch_jump(end, after);
                    }
                    return Ok(());
                }
                self.compile_expr(left)?;
                self.compile_expr(right)?;
                match op {
                    Op::Add => self.chunk.emit(OpCode::Add, 0),
                    Op::Subtract => self.chunk.emit(OpCode::Subtract, 0),
                    Op::Multiply => self.chunk.emit(OpCode::Multiply, 0),
                    Op::Divide => self.chunk.emit(OpCode::Divide, 0),
                    Op::Modulo => self.chunk.emit(OpCode::Modulo, 0),
                    Op::Power => self.chunk.emit(OpCode::Power, 0),
                    Op::Equal => self.chunk.emit(OpCode::Equal, 0),
                    Op::NotEqual => self.chunk.emit(OpCode::NotEqual, 0),
                    Op::Greater => self.chunk.emit(OpCode::Greater, 0),
                    Op::GreaterEqual => self.chunk.emit(OpCode::GreaterEqual, 0),
                    Op::Less => self.chunk.emit(OpCode::Less, 0),
                    Op::LessEqual => self.chunk.emit(OpCode::LessEqual, 0),
                    Op::In => self.chunk.emit(OpCode::In, 0),
                    Op::NotIn => self.chunk.emit(OpCode::NotIn, 0),
                    _ => return Err("العملية غير مدعومة بعد في محرك البايت كود".into()),
                };
            }
            Expr::Unary(op, val) => {
                self.compile_expr(val)?;
                match op {
                    Op::Negate => self.chunk.emit(OpCode::Negate, 0),
                    Op::Not => self.chunk.emit(OpCode::Not, 0),
                    _ => return Err("العملية الأحادية غير مدعومة بعد في البايت كود".into()),
                };
            }
            Expr::List(items) => {
                for item in items {
                    self.compile_expr(item)?;
                }
                self.chunk.emit(OpCode::BuildList(items.len()), 0);
            }
            Expr::Map(pairs) => {
                for (k, v) in pairs {
                    let k_idx = self.chunk.add_constant(Value::Text(k.clone()));
                    self.chunk.emit(OpCode::Constant(k_idx), 0);
                    self.compile_expr(v)?;
                }
                self.chunk.emit(OpCode::BuildMap(pairs.len()), 0);
            }
            Expr::Index(target, idx) => {
                self.compile_expr(target)?;
                self.compile_expr(idx)?;
                self.chunk.emit(OpCode::GetIndex, 0);
            }
            Expr::AssignIndex(name, idx, val) => {
                self.compile_expr(idx)?;
                self.compile_expr(val)?;
                self.chunk.emit(OpCode::SetIndex(name.clone()), 0);
            }
            Expr::Call(name, args) => {
                for arg in args {
                    self.compile_expr(arg)?;
                }
                self.chunk.emit(OpCode::CallBuiltin(name.clone(), args.len()), 0);
            }
            Expr::FString(segments) => {
                let empty_idx = self.chunk.add_constant(Value::Text(String::new()));
                self.chunk.emit(OpCode::Constant(empty_idx), 0);
                for seg in segments {
                    self.compile_expr(seg)?;
                    self.chunk.emit(OpCode::Add, 0);
                }
            }
            Expr::Slice(target, start, end, step) => {
                self.compile_expr(target)?;
                if let Some(s) = start {
                    self.compile_expr(s)?;
                } else {
                    let idx = self.chunk.add_constant(Value::Null);
                    self.chunk.emit(OpCode::Constant(idx), 0);
                }
                if let Some(e) = end {
                    self.compile_expr(e)?;
                } else {
                    let idx = self.chunk.add_constant(Value::Null);
                    self.chunk.emit(OpCode::Constant(idx), 0);
                }
                if let Some(st) = step {
                    self.compile_expr(st)?;
                } else {
                    let idx = self.chunk.add_constant(Value::Null);
                    self.chunk.emit(OpCode::Constant(idx), 0);
                }
                self.chunk.emit(OpCode::Slice, 0);
            }
            Expr::ListComprehension { expr, var, iterable, condition } => {
                self.chunk.emit(OpCode::BuildList(0), 0);
                self.compile_expr(iterable)?;
                self.chunk.emit(OpCode::IterInit, 0);
                let loop_start = self.chunk.instructions.len();
                let iter_next = self.chunk.emit(OpCode::IterNext(var.clone(), 0), 0);

                if let Some(cond) = condition {
                    self.compile_expr(cond)?;
                    let jump_skip = self.chunk.emit(OpCode::JumpIfFalse(0), 0);
                    self.compile_expr(expr)?;
                    self.chunk.emit(OpCode::ListAppend(3), 0);
                    let after_append = self.chunk.instructions.len();
                    self.chunk.patch_jump(jump_skip, after_append);
                } else {
                    self.compile_expr(expr)?;
                    self.chunk.emit(OpCode::ListAppend(3), 0);
                }

                self.chunk.emit(OpCode::Jump(loop_start), 0);
                let loop_end = self.chunk.instructions.len();
                self.chunk.patch_jump(iter_next, loop_end);
                self.chunk.emit(OpCode::IterPop, 0);
            }
            Expr::MethodCall(target, method_name, args) => {
                self.compile_expr(target)?;
                for arg in args {
                    self.compile_expr(arg)?;
                }
                self.chunk.emit(OpCode::CallMethod(method_name.clone(), args.len()), 0);
            }
            Expr::GetProperty(target, prop) => {
                self.compile_expr(target)?;
                self.chunk.emit(OpCode::GetProperty(prop.clone()), 0);
            }
            Expr::SetProperty(target, prop, val) => {
                self.compile_expr(target)?;
                self.compile_expr(val)?;
                self.chunk.emit(OpCode::SetProperty(prop.clone()), 0);
            }
            Expr::Lambda(params, body) => {
                self.fn_depth += 1;
                let compiled = self.compile_sub_with_params(body, params.clone());
                self.fn_depth -= 1;
                let index = compiled?;
                if self.fn_depth > 0 {
                    self.chunk.emit(OpCode::MakeClosure(index), 0);
                } else {
                    let idx = self.chunk.add_constant(Value::LambdaRef(index));
                    self.chunk.emit(OpCode::Constant(idx), 0);
                }
            }
            Expr::AssignUnpack(..) => {
                return Err("فك التعبئة غير مسموح كتعبير مستقل داخل تعبير آخر".into());
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_vm_basic_arithmetic() {
        let mut vm = VM::new();
        let src = r#"
دع س = 15
دع ص = 3
اطبع(س * ص + 5)
"#;
        let out = vm.run_source(src).unwrap();
        assert_eq!(out, ["50"]);
    }

    #[test]
    fn test_vm_collections_and_builtins() {
        let mut vm = VM::new();
        let src = r#"
دع درجات = [10, 20, 30]
اطبع(مجموع(درجات))
اطبع(متوسط(درجات))
اطبع(طول(درجات))
"#;
        let out = vm.run_source(src).unwrap();
        assert_eq!(out, ["60", "20", "3"]);
    }

    #[test]
    fn test_vm_runs_user_functions_and_catches_thrown_errors() {
        // الدوال صارت مدعومة: نتأكد أنها تعمل فعلاً
        let mut vm = VM::new();
        let out = vm.run_source("دالة اجمع(أ، ب) { أرجع أ + ب } اطبع(اجمع(2، 3))").unwrap();
        assert_eq!(out, ["5"]);
        // وارمِ/التقط يعملان: الخطأ المرفوع يصل إلى كتلة الالتقاط
        let mut vm2 = VM::new();
        let caught = vm2.run_source("حاول { ارمِ \"خطأ\" } التقط (هـ) { اطبع(هـ) }").unwrap();
        assert_eq!(caught, ["خطأ"]);
    }

    #[test]
    fn test_vm_in_and_not_in() {
        let mut vm = VM::new();
        let src = r#"
دع قائمة = [10, 20, 30]
اطبع(20 في قائمة)
اطبع(99 ليس في قائمة)
اطبع(50 في قائمة)
"#;
        let out = vm.run_source(src).unwrap();
        assert_eq!(out, ["صحيح", "صحيح", "خطأ"]);
    }

    #[test]
    fn test_vm_unpacking() {
        let mut vm = VM::new();
        let src = r#"
دع أ، ب = [100, 200]
اطبع(أ)
اطبع(ب)
أ، ب = [ب، أ]
اطبع(أ)
اطبع(ب)
"#;
        let out = vm.run_source(src).unwrap();
        assert_eq!(out, ["100", "200", "200", "100"]);
    }

    #[test]
    fn test_vm_fstring() {
        let mut vm = VM::new();
        let src = r#"
دع اسم = "لسان"
دع عدد = 42
اطبع(ن"لغة {اسم} رقم {عدد}")
"#;
        let out = vm.run_source(src).unwrap();
        assert_eq!(out, ["لغة لسان رقم 42"]);
    }

    #[test]
    fn test_vm_slicing() {
        let mut vm = VM::new();
        let src = r#"
دع أرقام = [10, 20, 30, 40, 50]
اطبع(أرقام[1:4])
اطبع(أرقام[:2])
اطبع(أرقام[3:])
اطبع(أرقام[::-1])
دع نص = "العربية"
اطبع(نص[:6])
"#;
        let out = vm.run_source(src).unwrap();
        assert_eq!(out, [
            "[20، 30، 40]",
            "[10، 20]",
            "[40، 50]",
            "[50، 40، 30، 20، 10]",
            "العربي"
        ]);
    }

    #[test]
    fn test_vm_list_comprehension() {
        let mut vm = VM::new();
        let src = r#"
دع مربعات = [س * س لكل س في [1, 2, 3, 4, 5]]
اطبع(مربعات)
دع زوجي = [س لكل س في [1, 2, 3, 4, 5, 6] إذا س % 2 == 0]
اطبع(زوجي)
"#;
        let out = vm.run_source(src).unwrap();
        assert_eq!(out, [
            "[1، 4، 9، 16، 25]",
            "[2، 4، 6]"
        ]);
    }

    #[test]
    fn test_vm_method_calls() {
        let mut vm = VM::new();
        let src = r#"
دع قائمة = [30, 10, 20]
قائمة.أضف(40)
اطبع(قائمة.طول())
اطبع(قائمة.فرز())
اطبع(قائمة.عكس())
اطبع(قائمة.مجموع())
دع نص = "أ،ب،ج"
اطبع(نص.تقسيم("،"))
"#;
        let out = vm.run_source(src).unwrap();
        assert_eq!(out, [
            "4",
            "[10، 20، 30، 40]",
            "[40، 20، 10، 30]",
            "100",
            "[\"أ\"، \"ب\"، \"ج\"]"
        ]);
    }

    #[test]
    fn test_vm_property_access() {
        let mut vm = VM::new();
        let src = r#"
دع كائن = {"اسم": "أحمد", "عمر": 30}
اطبع(كائن.اسم)
كائن.اسم = "سعيد"
اطبع(كائن.اسم)
"#;
        let out = vm.run_source(src).unwrap();
        assert_eq!(out, [
            "أحمد",
            "سعيد"
        ]);
    }
}
