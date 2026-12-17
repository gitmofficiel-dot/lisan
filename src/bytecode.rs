use crate::runtime::Value;

/// أوامر بايت كود للآلة الافتراضية للغة لسان (Lisan Virtual Machine Bytecode)
#[derive(Debug, Clone, PartialEq)]
pub enum OpCode {
    /// تحميل ثابت من جدول الثوابت إلى المكدس
    Constant(usize),
    /// تحميل قيمة خالية
    Null,
    /// تحميل قيمة منطقية (صحيح)
    True,
    /// تحميل قيمة منطقية (خطأ)
    False,

    /// العمليات الحسابية
    Add,
    Subtract,
    Multiply,
    Divide,
    Modulo,
    Power,
    Negate,

    /// العمليات المنطقية والمقارنات
    Not,
    Equal,
    NotEqual,
    Greater,
    GreaterEqual,
    Less,
    LessEqual,
    In,
    NotIn,

    /// إدارة المتغيرات العامة
    DefineGlobal(String),
    /// تعريف متغير محلي داخل النطاق الحالي (جسم دالة أو طريقة)
    DefineLocal(String),
    GetGlobal(String),
    SetGlobal(String),
    UnpackDefine(Vec<String>),
    UnpackAssign(Vec<String>),

    /// القفز والتحكم بالتدفق
    Jump(usize),
    JumpIfFalse(usize),
    IterInit,
    IterNext(String, usize),
    IterPop,

    /// بناء المجموعات
    BuildList(usize),
    BuildMap(usize),
    GetIndex,
    SetIndex(String),
    Slice,
    ListAppend(usize),

    /// الخصائص واستدعاء الطرق
    GetProperty(String),
    SetProperty(String),
    CallMethod(String, usize),

    /// حاول/التقط/أخيرًا: فهارس الكتل الفرعية
    TryCatch(usize, Option<usize>, Option<usize>, Option<String>),
    /// تنفيذ كتلة فرعية (تستخدمها جملة استخدم)
    RunBlock(usize),
    /// إشارة توقف من كتلة داخلية (توقف)
    BreakSignal,
    /// إشارة متابعة من كتلة داخلية (تابع)
    ContinueSignal,
    /// استهلاك إشارة التوقف أو المتابعة عند حدود حلقة: (بداية الحلقة، نهايتها)
    LoopSignalJump(usize, usize),
    /// رفع خطأ بقيمة (جملة ارمِ)
    Throw,

    /// استدعاء الدوال والدوال المدمجة
    CallBuiltin(String, usize),
    /// إنشاء دالة مغلقة تلتقط المتغيرات المحلية الحالية (فهرس جسمها في الكتلة الأم)
    MakeClosure(usize),
    Print,
    Pop,
    Return,
}

/// تعريف صنف داخل كتلة البايت كود: أب اختياري وأسماء طرقه
#[derive(Debug, Clone, Default)]
pub struct ClassInfo {
    pub parent: Option<String>,
    pub methods: Vec<String>,
}

/// كتلة بايت كود مجمعة تحتوي التعليمات وجدول الثوابت
#[derive(Debug, Clone, Default)]
pub struct Chunk {
    pub instructions: Vec<OpCode>,
    pub constants: Vec<Value>,
    pub lines: Vec<usize>,
    /// نقطة دخول كل دالة معرّفة في هذه الكتلة: الاسم ← فهرس التعليمة الأولى في الجسم
    pub functions: std::collections::HashMap<String, usize>,
    /// أسماء وسائط كل دالة، بالترتيب
    pub function_params: std::collections::HashMap<String, Vec<String>>,
    /// الأصناف المعرّفة في هذه الكتلة
    pub classes: std::collections::HashMap<String, ClassInfo>,
    /// كتل فرعية: أجسام حاول/التقط/أخيرًا
    pub blocks: Vec<Chunk>,
    /// اسم الوسيط المتغير لكل دالة إن وجد
    pub function_varargs: std::collections::HashMap<String, Option<String>>,
    /// القيم الافتراضية لوسائط كل دالة (لايشء عندما لا يوجد افتراضي أو لا يمكن حسابه وقت الترجمة)
    pub function_defaults: std::collections::HashMap<String, Vec<Option<Value>>>,
    /// أسماء وسائط كل كتلة فرعية (للدوال المجهولة)
    pub block_params: Vec<Vec<String>>,
}

impl Chunk {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_constant(&mut self, value: Value) -> usize {
        self.constants.push(value);
        self.constants.len() - 1
    }

    pub fn emit(&mut self, op: OpCode, line: usize) -> usize {
        self.instructions.push(op);
        self.lines.push(line);
        self.instructions.len() - 1
    }

    /// القيمة الافتراضية للوسيط رقم `index` في الدالة المسماة
    pub fn default_for(&self, name: &str, index: usize) -> Value {
        match self.function_defaults.get(name).and_then(|defaults| defaults.get(index).cloned().flatten()) {
            Some(value) => crate::vm::fresh_copy(&value),
            None => Value::Null,
        }
    }

    pub fn patch_jump(&mut self, jump_index: usize, target: usize) {
        match &mut self.instructions[jump_index] {
            OpCode::Jump(dest) | OpCode::JumpIfFalse(dest) | OpCode::IterNext(_, dest) => {
                *dest = target;
            }
            OpCode::LoopSignalJump(_, dest) => {
                *dest = target;
            }
            _ => panic!("محاولة تعديل قفزة غير صحيحة في البايت كود"),
        }
    }
}
