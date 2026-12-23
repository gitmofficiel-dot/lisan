//! Native (ahead-of-time) compiler: Lisan AST -> LLVM IR -> machine code via Clang.
//! The emitted executable never includes the Rust interpreter or serialized AST.
use crate::ast::{Expr, Function, Op, Stmt};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Type { Number, Boolean, Text, NumberList, TextList, Instance(usize), Map, Dynamic }
impl Type {
    fn llvm(self) -> &'static str { match self { Self::Number => "double", Self::Boolean => "i1", Self::Text => "ptr", Self::NumberList => "{ i64, ptr }", Self::TextList => "{ i64, ptr }", Self::Instance(_) => "ptr", Self::Map => "ptr", Self::Dynamic => "ptr" } }
    fn arabic(self) -> &'static str { match self { Self::Number => "عدد", Self::Boolean => "منطقي", Self::Text => "نص", Self::NumberList => "قائمة أرقام", Self::TextList => "قائمة نصوص", Self::Instance(_) => "كائن", Self::Map => "قاموس", Self::Dynamic => "قيمة" } }
    fn suffix(self) -> String { match self { Self::Number => "num".to_string(), Self::Boolean => "bool".to_string(), Self::Text => "txt".to_string(), Self::NumberList => "list".to_string(), Self::TextList => "tlist".to_string(), Self::Instance(k) => format!("inst{}",k), Self::Map => "map".to_string(), Self::Dynamic => "val".to_string() } }
    fn default_operand(self) -> &'static str { match self { Self::Number => "0.0", Self::Boolean => "false", Self::Text => "null", Self::NumberList => "zeroinitializer", Self::TextList => "zeroinitializer", Self::Instance(_) => "null", Self::Map => "null", Self::Dynamic => "null" } }
}
fn field_size(t:Type)->i64 { match t { Type::Number=>8, Type::Boolean=>1, Type::Text=>8, Type::NumberList|Type::TextList=>16, Type::Instance(_)=>8, Type::Map=>8, Type::Dynamic=>8 } }
fn is_self(expr:&Expr)->bool { matches!(expr.unwrap_spanned(), Expr::Variable(n) if n=="هذا") }
fn infer_field_type(expr:&Expr, params:&HashMap<String,Type>)->Result<Type,String> {
    match expr.unwrap_spanned() {
        Expr::Number(_)=>Ok(Type::Number),
        Expr::Text(_)=>Ok(Type::Text),
        Expr::Bool(_)=>Ok(Type::Boolean),
        Expr::Variable(n)=>params.get(n).copied().ok_or_else(||format!("لا يمكن استنتاج نوع الحقل من المتغير '{}'",n)),
        Expr::Binary(a,_,b)=>{infer_field_type(a,params)?;infer_field_type(b,params)?;Ok(Type::Number)}
        Expr::Call(n,a)=>{
            match n.as_str() {
                "نص" if a.len()==1=>Ok(Type::Text),
                "عدد" if a.len()==1=>Ok(Type::Number),
                "طول" if a.len()==1=>Ok(Type::Number),
                "قسّم" if a.len()==2=>Ok(Type::TextList),
                _=>Err(format!("لا يمكن استنتاج نوع الحقل من استدعاء '{}'",n)),
            }
        }
        Expr::List(items)=>{
            if items.is_empty(){return Ok(Type::NumberList);}
            match infer_field_type(&items[0],params)? { Type::Number=>Ok(Type::NumberList), Type::Text=>Ok(Type::TextList), _=>Err("نوع قائمة الحقل غير مدعوم".into()) }
        }
        Expr::Map(_)=>Ok(Type::Map),
        Expr::Unary(_,inner)=>infer_field_type(inner,params),
        _=>Err("لا يمكن استنتاج نوع الحقل في المترجم الأصلي".into()),
    }
}
fn collect_self_fields(stmt:&Stmt, params:&HashMap<String,Type>, out:&mut Vec<(String,Type)>)->Result<(),String> {
    match stmt.unwrap_spanned() {
        Stmt::Expr(inner) => {
            if let Expr::SetProperty(target,field,value)=inner.unwrap_spanned() {
                if is_self(target) { let t=infer_field_type(value,params)?; if !out.iter().any(|(n,_)|n==field){out.push((field.clone(),t));} }
            }
        }
        Stmt::Block(b)=>{for s in b{collect_self_fields(s,params,out)?;}}
        Stmt::If(_,a,b)=>{for s in a{collect_self_fields(s,params,out)?;} if let Some(b)=b{for s in b{collect_self_fields(s,params,out)?;}}}
        Stmt::While(_,b)=>{for s in b{collect_self_fields(s,params,out)?;}}
        Stmt::ForEach(_,_,b)=>{for s in b{collect_self_fields(s,params,out)?;}}
        _=>{}
    }
    Ok(())
}
#[derive(Clone)]
struct Value { ty: Type, operand: String }
#[derive(Clone)]
struct Binding { ty: Type, ptr: String }
struct LoopTarget { continue_label: String, break_label: String }

struct FunctionWriter<'a> {
    module: &'a mut Module,
    lines: Vec<String>,
    scopes: Vec<HashMap<String, Binding>>,
    loops: Vec<LoopTarget>,
    next: usize,
    terminated: bool,
    in_function: bool,
    return_type: Option<Type>,
    }

impl<'a> FunctionWriter<'a> {
    fn new(module: &'a mut Module, in_function: bool) -> Self {
        Self { module, lines: vec!["entry:".into()], scopes: vec![HashMap::new()], loops: Vec::new(), next: 0, terminated: false, in_function , return_type: None}
    }
    fn new_reg(&mut self) -> String { let i=self.next; self.next+=1; format!("%t{}", i) }
    fn new_label(&mut self, prefix: &str) -> String { let i=self.next; self.next+=1; format!("{}.{}",prefix,i) }
    fn instruction(&mut self, s: impl Into<String>) { self.lines.push(format!("  {}",s.into())); }
    // LLVM alloca in the function entry avoids unbounded stack growth inside loops.
    fn entry_alloca(&mut self, s: impl Into<String>) { self.lines.insert(1,format!("  {}",s.into())); }
    fn branch(&mut self, label: &str) { self.instruction(format!("br label %{}",label)); self.terminated=true; }
    fn label(&mut self, label: &str) { self.lines.push(format!("{}:",label)); self.terminated=false; }
    fn scope<F>(&mut self, f: F) -> Result<(), String> where F: FnOnce(&mut Self)->Result<(),String> {
        self.scopes.push(HashMap::new()); let result=f(self); self.scopes.pop(); result
    }
    fn lookup(&self, name:&str)->Result<Binding,String> {
        self.scopes.iter().rev().find_map(|m|m.get(name)).cloned()
            .ok_or_else(||format!("المتغير '{}' غير معرّف أثناء الترجمة الأصلية",name))
    }
    fn register(&mut self, name:&str, value:Value)->Result<(),String> {
        if self.scopes.last().unwrap().contains_key(name) {return Err(format!("المتغير '{}' معرّف مسبقًا في الكتلة",name));}
        let ptr=self.new_reg(); let llvm=value.ty.llvm();
        self.entry_alloca(format!("{} = alloca {}",ptr,llvm));
        self.instruction(format!("store {} {}, ptr {}",llvm,value.operand,ptr));
        self.scopes.last_mut().unwrap().insert(name.into(),Binding { ty:value.ty,ptr }); Ok(())
    }
    fn requires(&self, value:&Value, expected:Type, what:&str)->Result<(),String> {
        if value.ty!=expected {return Err(format!("{} تتطلب {}، لكن القيمة {}",what,expected.arabic(),value.ty.arabic()));} Ok(())
    }
    fn convert_to_text(&mut self, value: Value) -> Result<Value,String> {
        match value.ty {
            Type::Text => Ok(value),
            Type::Boolean => {
                let reg=self.new_reg();
                self.instruction(format!("{} = select i1 {}, ptr @.true_text, ptr @.false_text",reg,value.operand));
                Ok(Value{ty:Type::Text,operand:reg})
            }
            Type::Number => {
                let ptr=self.new_reg();
                self.instruction(format!("{} = call ptr @lisan_num_text(double {})",ptr,value.operand));
                Ok(Value{ty:Type::Text,operand:ptr})
            }
            Type::NumberList | Type::TextList => self.list_to_text(&value),
            Type::Instance(_) => Err("لا يمكن دمج كائن صنف مع نص مباشرة في المترجم الأصلي".into()),
            Type::Dynamic => {
                let reg=self.new_reg();
                self.instruction(format!("{} = call ptr @lisan_value_as_text(ptr {})",reg,value.operand));
                Ok(Value{ty:Type::Text,operand:reg})
            }
            Type::Map => self.map_to_text(&value),
        }
    }
    fn reject_unless(&mut self, condition:String, message:&str) {
        let ok=self.new_label("guard.ok");let bad=self.new_label("guard.error");
        self.instruction(format!("br i1 {}, label %{}, label %{}",condition,ok,bad));self.terminated=true;
        self.label(&bad);
        let sym=self.module.intern_text(message);
        self.instruction(format!("call i32 @puts(ptr @{})",sym));
        self.instruction("call void @exit(i32 1)");
        self.instruction("unreachable");self.terminated=true;
        self.label(&ok);
    }
    fn list_length_and_data(&mut self,list:&Value)->(String,String) {
        let len=self.new_reg();self.instruction(format!("{} = extractvalue {{ i64, ptr }} {}, 0",len,list.operand));
        let ptr=self.new_reg();self.instruction(format!("{} = extractvalue {{ i64, ptr }} {}, 1",ptr,list.operand));
        (len,ptr)
    }
    fn list_item_ptr(&mut self,list:&Value,index:Value)->Result<String,String> {
        self.list_item_ptr_typed(list,index,"double")
    }
    fn list_item_ptr_typed(&mut self,list:&Value,index:Value,elem:&str)->Result<String,String> {
        self.requires(&index,Type::Number,"فهرس القائمة")?;
        let (len,data)=self.list_length_and_data(list);
        let is_finite=self.new_reg();
        self.instruction(format!("{} = fcmp ord double {}, {}",is_finite,index.operand,index.operand));
        let integral=self.new_reg();
        self.instruction(format!("{} = call double @llvm.floor.f64(double {})",integral,index.operand));
        self.module.intrinsics.insert("floor".into());
        let is_int=self.new_reg();self.instruction(format!("{} = fcmp oeq double {}, {}",is_int,index.operand,integral));
        let positive=self.new_reg();self.instruction(format!("{} = fcmp oge double {}, 0.0",positive,index.operand));
        let len_float=self.new_reg();self.instruction(format!("{} = uitofp i64 {} to double",len_float,len));
        let in_range=self.new_reg();self.instruction(format!("{} = fcmp olt double {}, {}",in_range,index.operand,len_float));
        let ok_a=self.new_reg();self.instruction(format!("{} = and i1 {}, {}",ok_a,is_finite,is_int));
        let ok_b=self.new_reg();self.instruction(format!("{} = and i1 {}, {}",ok_b,positive,in_range));
        let ok=self.new_reg();self.instruction(format!("{} = and i1 {}, {}",ok,ok_a,ok_b));
        self.reject_unless(ok,"خطأ: فهرس القائمة خارج الحدود أو غير صحيح");
        let pos=self.new_reg();self.instruction(format!("{} = fptoui double {} to i64",pos,index.operand));
        let gep=self.new_reg();self.instruction(format!("{} = getelementptr {}, ptr {}, i64 {}",gep,elem,data,pos));
        Ok(gep)
    }
    fn build_text_list(&mut self,items:&[Value])->Result<Value,String> {
        if items.len()>100_000{return Err("تجاوزت القائمة الحد الأقصى المسموح".into());}
        let cap=items.len().max(1);
        let arr=self.new_reg(); self.instruction(format!("{} = call ptr @lisan_alloc(i64 {})",arr,cap*8));
        for (idx,item) in items.iter().enumerate(){
            self.requires(item,Type::Text,"عنصر القائمة")?;
            let addr=self.new_reg(); self.instruction(format!("{} = getelementptr ptr, ptr {}, i64 {}",addr,arr,idx));
            self.instruction(format!("store ptr {}, ptr {}",item.operand,addr));
        }
        let first=self.new_reg(); self.instruction(format!("{} = insertvalue {{ i64, ptr }} poison, i64 {}, 0",first,items.len()));
        let second=self.new_reg(); self.instruction(format!("{} = insertvalue {{ i64, ptr }} {}, ptr {}, 1",second,first,arr));
        Ok(Value{ty:Type::TextList,operand:second})
    }
    fn build_numeric_list(&mut self,items:&[Value])->Result<Value,String> {
        if items.len()>100_000{return Err("تجاوزت القائمة الحد الأقصى المسموح".into());}
        let cap=items.len().max(1);
        let arr=self.new_reg();let byte_size = cap * 8; self.instruction(format!("{} = call ptr @lisan_alloc(i64 {})", arr, byte_size));
        for (idx,item) in items.iter().enumerate(){
            self.requires(item,Type::Number,"عنصر القائمة")?;
            let addr=self.new_reg();self.instruction(format!("{} = getelementptr [{} x double], ptr {}, i64 0, i64 {}",addr,cap,arr,idx));
            self.instruction(format!("store double {}, ptr {}",item.operand,addr));
        }
        let first=self.new_reg();self.instruction(format!("{} = insertvalue {{ i64, ptr }} poison, i64 {}, 0",first,items.len()));
        let second=self.new_reg();self.instruction(format!("{} = insertvalue {{ i64, ptr }} {}, ptr {}, 1",second,first,arr));
        Ok(Value{ty:Type::NumberList,operand:second})
    }
    fn for_each(&mut self,name:&str,iterable:&Expr,body:&[Stmt])->Result<(),String> {
        if let Expr::Call(function,args)=iterable.unwrap_spanned() {
            if function=="مدى" {return self.for_range(name,args,body);}
        }
        let list=self.generate_expr(iterable)?;
        if list.ty==Type::Text {
            let length=self.new_reg();self.instruction(format!("{} = call i64 @lisan_utf8_len(ptr {})",length,list.operand));
            let index_ptr=self.new_reg();self.entry_alloca(format!("{} = alloca i64",index_ptr));
            self.instruction(format!("store i64 0, ptr {}",index_ptr));
            let cond=self.new_label("eachtxt.cond");let step=self.new_label("eachtxt.step");
            let work=self.new_label("eachtxt.body");let end=self.new_label("eachtxt.end");
            self.branch(&cond);self.label(&cond);
            let index=self.new_reg();self.instruction(format!("{} = load i64, ptr {}",index,index_ptr));
            let test=self.new_reg();self.instruction(format!("{} = icmp ult i64 {}, {}",test,index,length));
            self.instruction(format!("br i1 {}, label %{}, label %{}",test,work,end));self.terminated=true;
            self.label(&work);
            let character=self.new_reg();self.instruction(format!("{} = call ptr @lisan_utf8_char(ptr {}, i64 {})",character,list.operand,index));
            self.loops.push(LoopTarget{continue_label:step.clone(),break_label:end.clone()});
            let r=self.scope(|this|{this.register(name,Value{ty:Type::Text,operand:character})?;this.statements(body)});
            self.loops.pop();r?;
            if !self.terminated{self.branch(&step);}
            self.label(&step);
            let current=self.new_reg();self.instruction(format!("{} = load i64, ptr {}",current,index_ptr));
            let next=self.new_reg();self.instruction(format!("{} = add i64 {}, 1",next,current));
            self.instruction(format!("store i64 {}, ptr {}",next,index_ptr));
            self.branch(&cond);self.label(&end);
            return Ok(());
        }
        if list.ty!=Type::NumberList && list.ty!=Type::TextList {return Err(format!("حلقة لكل تتطلب قائمة أرقام أو قائمة نصوص أو نصًا، لكن القيمة {}",list.ty.arabic()));}
        let (length,data)=self.list_length_and_data(&list);
        let index_ptr=self.new_reg();self.entry_alloca(format!("{} = alloca i64",index_ptr));
        self.instruction(format!("store i64 0, ptr {}",index_ptr));
        let cond=self.new_label("foreach.cond");let step=self.new_label("foreach.step");
        let work=self.new_label("foreach.body");let end=self.new_label("foreach.end");
        self.branch(&cond);self.label(&cond);
        let index=self.new_reg();self.instruction(format!("{} = load i64, ptr {}",index,index_ptr));
        let test=self.new_reg();self.instruction(format!("{} = icmp ult i64 {}, {}",test,index,length));
        self.instruction(format!("br i1 {}, label %{}, label %{}",test,work,end));self.terminated=true;
        self.label(&work);
        let element=if list.ty==Type::NumberList {
            let gep=self.new_reg();self.instruction(format!("{} = getelementptr double, ptr {}, i64 {}",gep,data,index));
            let value=self.new_reg();self.instruction(format!("{} = load double, ptr {}",value,gep));
            Value{ty:Type::Number,operand:value}
        } else {
            let gep=self.new_reg();self.instruction(format!("{} = getelementptr ptr, ptr {}, i64 {}",gep,data,index));
            let value=self.new_reg();self.instruction(format!("{} = load ptr, ptr {}",value,gep));
            Value{ty:Type::Text,operand:value}
        };
        self.loops.push(LoopTarget{continue_label:step.clone(),break_label:end.clone()});
        let r=self.scope(|this|{this.register(name,element)?;this.statements(body)});
        self.loops.pop();r?;
        if !self.terminated{self.branch(&step);}
        self.label(&step);
        let current=self.new_reg();self.instruction(format!("{} = load i64, ptr {}",current,index_ptr));
        let next=self.new_reg();self.instruction(format!("{} = add i64 {}, 1",next,current));
        self.instruction(format!("store i64 {}, ptr {}",next,index_ptr));
        self.branch(&cond);self.label(&end);Ok(())
    }
    fn for_range(&mut self,name:&str,args:&[Expr],body:&[Stmt])->Result<(),String>{
        if !(1..=3).contains(&args.len()){return Err("مدى تقبل من معامل إلى ثلاثة".into());}
        let mut params=Vec::new();
        for arg in args {let v=self.generate_expr(arg)?;self.requires(&v,Type::Number,"معامل مدى")?;params.push(v.operand);}
        let (start,end,step)=match params.len(){1=>("0.0".to_string(),params[0].clone(),"1.0".to_string()),2=>(params[0].clone(),params[1].clone(),"1.0".to_string()),_=>(params[0].clone(),params[1].clone(),params[2].clone())};
        let step_good=self.new_reg();self.instruction(format!("{} = fcmp une double {}, 0.0",step_good,step));
        self.reject_unless(step_good,"خطأ: خطوة مدى لا يجوز أن تكون صفرًا");
        let ptr=self.new_reg();self.entry_alloca(format!("{} = alloca double",ptr));
        self.instruction(format!("store double {}, ptr {}",start,ptr));
        let cond=self.new_label("range.cond");let body_label=self.new_label("range.body");
        let step_label=self.new_label("range.step");let done=self.new_label("range.end");
        self.branch(&cond);self.label(&cond);
        let current=self.new_reg();self.instruction(format!("{} = load double, ptr {}",current,ptr));
        let upwards=self.new_reg();self.instruction(format!("{} = fcmp ogt double {}, 0.0",upwards,step));
        let less=self.new_reg();self.instruction(format!("{} = fcmp olt double {}, {}",less,current,end));
        let greater=self.new_reg();self.instruction(format!("{} = fcmp ogt double {}, {}",greater,current,end));
        let active=self.new_reg();self.instruction(format!("{} = select i1 {}, i1 {}, i1 {}",active,upwards,less,greater));
        self.instruction(format!("br i1 {}, label %{}, label %{}",active,body_label,done));self.terminated=true;
        self.label(&body_label);
        self.loops.push(LoopTarget{continue_label:step_label.clone(),break_label:done.clone()});
        let r=self.scope(|this|{this.register(name,Value{ty:Type::Number,operand:current})?;this.statements(body)});
        self.loops.pop();r?;
        if !self.terminated{self.branch(&step_label);}
        self.label(&step_label);
        let saved=self.new_reg();self.instruction(format!("{} = load double, ptr {}",saved,ptr));
        let next=self.new_reg();self.instruction(format!("{} = fadd double {}, {}",next,saved,step));
        self.instruction(format!("store double {}, ptr {}",next,ptr));
        self.branch(&cond);self.label(&done);Ok(())
    }
    fn field_of(&self, cid:usize, field:&str) -> Result<(usize,Type),String> {
        self.module.classes[cid].fields.iter().position(|(n,_)|n==field)
            .map(|i| (i, self.module.classes[cid].fields[i].1))
            .ok_or_else(||format!("الحقل '{}' غير معروف في الصنف '{}'",field,self.module.classes[cid].name))
    }
    fn json_text(&mut self, value:&Value) -> Result<Value,String> {
        match value.ty {
            Type::Dynamic=>{let r=self.new_reg();self.instruction(format!("{} = call ptr @lisan_value_json(ptr {})",r,value.operand));Ok(Value{ty:Type::Text,operand:r})}
            Type::Number=>{let b=self.new_reg();self.instruction(format!("{} = call ptr @lisan_num_text(double {})",b,value.operand));Ok(Value{ty:Type::Text,operand:b})}
            Type::Boolean=>{let r=self.new_reg();self.instruction(format!("{} = select i1 {}, ptr @.json_true, ptr @.json_false",r,value.operand));Ok(Value{ty:Type::Text,operand:r})}
            Type::Text=>{
                let len=self.new_reg();self.instruction(format!("{} = call i64 @strlen(ptr {})",len,value.operand));
                let room=self.new_reg();self.instruction(format!("{} = add i64 {}, 3",room,len));
                let b=self.new_reg();self.instruction(format!("{} = call ptr @lisan_alloc(i64 {})",b,room));
                self.instruction(format!("store i8 34, ptr {}",b));
                let dst=self.new_reg();self.instruction(format!("{} = getelementptr i8, ptr {}, i64 1",dst,b));
                self.instruction(format!("call ptr @memcpy(ptr {}, ptr {}, i64 {})",dst,value.operand,len));
                let c1=self.new_reg();self.instruction(format!("{} = add i64 {}, 1",c1,len));
                let cp=self.new_reg();self.instruction(format!("{} = getelementptr i8, ptr {}, i64 {}",cp,b,c1));
                self.instruction(format!("store i8 34, ptr {}",cp));
                let c2=self.new_reg();self.instruction(format!("{} = add i64 {}, 2",c2,len));
                let zp=self.new_reg();self.instruction(format!("{} = getelementptr i8, ptr {}, i64 {}",zp,b,c2));
                self.instruction(format!("store i8 0, ptr {}",zp));
                Ok(Value{ty:Type::Text,operand:b})
            }
            Type::Instance(cid)=>{
                let fields=self.module.classes[cid].fields.clone();
                let size=256+128*fields.len() as i64;
                let buf=self.new_reg();self.instruction(format!("{} = call ptr @lisan_alloc(i64 {})",buf,size));
                self.instruction(format!("store i8 0, ptr {}",buf));
                let open=self.module.intern_text("{");
                let close=self.module.intern_text("}");
                let comma=self.module.intern_text(", ");
                let g=self.new_reg();self.instruction(format!("{} = call ptr @strcat(ptr {}, ptr @{})",g,buf,open));
                for (i,(fname,fty)) in fields.iter().enumerate() {
                    let name_sym=self.module.intern_text(&format!("\"{}\": ",fname));
                    let a=self.new_reg();self.instruction(format!("{} = call ptr @strcat(ptr {}, ptr @{})",a,buf,name_sym));
                    let gep=self.new_reg();self.instruction(format!("{} = getelementptr %class.{}, ptr {}, i32 0, i32 {}",gep,cid,value.operand,i));
                    let raw=self.new_reg();self.instruction(format!("{} = load {}, ptr {}",raw,fty.llvm(),gep));
                    let field_val=Value{ty:*fty,operand:raw};
                    let json=self.json_text(&field_val)?;
                    let c=self.new_reg();self.instruction(format!("{} = call ptr @strcat(ptr {}, ptr {})",c,buf,json.operand));
                    if i+1<fields.len() {let sp=self.new_reg();self.instruction(format!("{} = call ptr @strcat(ptr {}, ptr @{})",sp,buf,comma));}
                }
                let z=self.new_reg();self.instruction(format!("{} = call ptr @strcat(ptr {}, ptr @{})",z,buf,close));
                Ok(Value{ty:Type::Text,operand:buf})
            }
            _=>Err("ترميز_json في المترجم الأصلي يدعم الأعداد والنصوص والمنطقي والكائنات فقط".into())
        }
    }
    fn map_to_text(&mut self, map:&Value) -> Result<Value,String> {
        let (count,keys,values,_)=self.map_parts(map);
        let open=self.module.intern_text("{");
        let close=self.module.intern_text("}");
        let sep=self.module.intern_text("، ");
        let colon=self.module.intern_text(": ");
        let squote=self.module.intern_text("'");
        let total_ptr=self.new_reg();self.entry_alloca(format!("{} = alloca i64",total_ptr));
        self.instruction(format!("store i64 3, ptr {}",total_ptr));
        let idx_ptr=self.new_reg();self.entry_alloca(format!("{} = alloca i64",idx_ptr));
        self.instruction(format!("store i64 0, ptr {}",idx_ptr));
        let mcond=self.new_label("mtot.cond");let mbody=self.new_label("mtot.body");let mend=self.new_label("mtot.alloc");
        self.branch(&mcond);self.label(&mcond);
        let mi=self.new_reg();self.instruction(format!("{} = load i64, ptr {}",mi,idx_ptr));
        let mmore=self.new_reg();self.instruction(format!("{} = icmp ult i64 {}, {}",mmore,mi,count));
        self.instruction(format!("br i1 {}, label %{}, label %{}",mmore,mbody,mend));self.terminated=true;
        self.label(&mbody);
        let kslot=self.new_reg();self.instruction(format!("{} = getelementptr ptr, ptr {}, i64 {}",kslot,keys,mi));
        let kptr=self.new_reg();self.instruction(format!("{} = load ptr, ptr {}",kptr,kslot));
        let klen=self.new_reg();self.instruction(format!("{} = call i64 @strlen(ptr {})",klen,kptr));
        let vslot=self.new_reg();self.instruction(format!("{} = getelementptr ptr, ptr {}, i64 {}",vslot,values,mi));
        let vptr=self.new_reg();self.instruction(format!("{} = load ptr, ptr {}",vptr,vslot));
        let vtxt=self.new_reg();self.instruction(format!("{} = call ptr @lisan_value_as_text(ptr {})",vtxt,vptr));
        let vlen=self.new_reg();self.instruction(format!("{} = call i64 @strlen(ptr {})",vlen,vtxt));
        let acc=self.new_reg();self.instruction(format!("{} = load i64, ptr {}",acc,total_ptr));
        let sum1=self.new_reg();self.instruction(format!("{} = add i64 {}, {}",sum1,acc,klen));
        let sum2=self.new_reg();self.instruction(format!("{} = add i64 {}, {}",sum2,sum1,vlen));
        let sum3=self.new_reg();self.instruction(format!("{} = add i64 {}, 4",sum3,sum2));
        self.instruction(format!("store i64 {}, ptr {}",sum3,total_ptr));
        let mnext=self.new_reg();self.instruction(format!("{} = add i64 {}, 1",mnext,mi));
        self.instruction(format!("store i64 {}, ptr {}",mnext,idx_ptr));
        self.branch(&mcond);
        self.label(&mend);
        let need=self.new_reg();self.instruction(format!("{} = load i64, ptr {}",need,total_ptr));
        let buffer=self.new_reg();self.instruction(format!("{} = call ptr @lisan_alloc(i64 {})",buffer,need));
        self.instruction(format!("store i8 0, ptr {}",buffer));
        let o=self.new_reg();self.instruction(format!("{} = call ptr @strcat(ptr {}, ptr @{})",o,buffer,open));
        self.instruction(format!("store i64 0, ptr {}",idx_ptr));
        let fcond=self.new_label("mfill.cond");let fbody=self.new_label("mfill.body");let fend=self.new_label("mfill.end");
        self.branch(&fcond);self.label(&fcond);
        let fi=self.new_reg();self.instruction(format!("{} = load i64, ptr {}",fi,idx_ptr));
        let fmore=self.new_reg();self.instruction(format!("{} = icmp ult i64 {}, {}",fmore,fi,count));
        self.instruction(format!("br i1 {}, label %{}, label %{}",fmore,fbody,fend));self.terminated=true;
        self.label(&fbody);
        let not_first=self.new_reg();self.instruction(format!("{} = icmp ugt i64 {}, 0",not_first,fi));
        let sep_label=self.new_label("mfill.sep");let item_label=self.new_label("mfill.item");
        self.instruction(format!("br i1 {}, label %{}, label %{}",not_first,sep_label,item_label));self.terminated=true;
        self.label(&sep_label);
        let s1=self.new_reg();self.instruction(format!("{} = call ptr @strcat(ptr {}, ptr @{})",s1,buffer,sep));
        self.branch(&item_label);
        self.label(&item_label);
        let k2slot=self.new_reg();self.instruction(format!("{} = getelementptr ptr, ptr {}, i64 {}",k2slot,keys,fi));
        let k2=self.new_reg();self.instruction(format!("{} = load ptr, ptr {}",k2,k2slot));
        let kq1=self.new_reg();self.instruction(format!("{} = call ptr @strcat(ptr {}, ptr @{})",kq1,buffer,squote));
        let k2cat=self.new_reg();self.instruction(format!("{} = call ptr @strcat(ptr {}, ptr {})",k2cat,buffer,k2));
        let kq2=self.new_reg();self.instruction(format!("{} = call ptr @strcat(ptr {}, ptr @{})",kq2,buffer,squote));
        let ccat=self.new_reg();self.instruction(format!("{} = call ptr @strcat(ptr {}, ptr @{})",ccat,buffer,colon));
        let v2slot=self.new_reg();self.instruction(format!("{} = getelementptr ptr, ptr {}, i64 {}",v2slot,values,fi));
        let v2=self.new_reg();self.instruction(format!("{} = load ptr, ptr {}",v2,v2slot));
        let v2txt=self.new_reg();self.instruction(format!("{} = call ptr @lisan_value_display(ptr {})",v2txt,v2));
        let v2cat=self.new_reg();self.instruction(format!("{} = call ptr @strcat(ptr {}, ptr {})",v2cat,buffer,v2txt));
        let fnext=self.new_reg();self.instruction(format!("{} = add i64 {}, 1",fnext,fi));
        self.instruction(format!("store i64 {}, ptr {}",fnext,idx_ptr));
        self.branch(&fcond);
        self.label(&fend);
        let last=self.new_reg();self.instruction(format!("{} = call ptr @strcat(ptr {}, ptr @{})",last,buffer,close));
        Ok(Value{ty:Type::Text,operand:buffer})
    }
    fn list_to_text(&mut self, list:&Value) -> Result<Value,String> {
        let (count,data)=self.list_length_and_data(list);
        let is_text = list.ty==Type::TextList;
        let open=self.module.intern_text("[");
        let close=self.module.intern_text("]");
        let sep=self.module.intern_text("، ");
        let quote=self.module.intern_text("\"");
        let total_ptr=self.new_reg();self.entry_alloca(format!("{} = alloca i64",total_ptr));
        self.instruction(format!("store i64 3, ptr {}",total_ptr));
        let idx_ptr=self.new_reg();self.entry_alloca(format!("{} = alloca i64",idx_ptr));
        self.instruction(format!("store i64 0, ptr {}",idx_ptr));
        let mcond=self.new_label("ltot.cond");let mbody=self.new_label("ltot.body");let mend=self.new_label("ltot.alloc");
        self.branch(&mcond);self.label(&mcond);
        let mi=self.new_reg();self.instruction(format!("{} = load i64, ptr {}",mi,idx_ptr));
        let mmore=self.new_reg();self.instruction(format!("{} = icmp ult i64 {}, {}",mmore,mi,count));
        self.instruction(format!("br i1 {}, label %{}, label %{}",mmore,mbody,mend));self.terminated=true;
        self.label(&mbody);
        let item_len=if is_text {
            let slot=self.new_reg();self.instruction(format!("{} = getelementptr ptr, ptr {}, i64 {}",slot,data,mi));
            let ptr=self.new_reg();self.instruction(format!("{} = load ptr, ptr {}",ptr,slot));
            let len=self.new_reg();self.instruction(format!("{} = call i64 @strlen(ptr {})",len,ptr));
            let with_quotes=self.new_reg();self.instruction(format!("{} = add i64 {}, 2",with_quotes,len));
            with_quotes
        } else {
            let slot=self.new_reg();self.instruction(format!("{} = getelementptr double, ptr {}, i64 {}",slot,data,mi));
            let num=self.new_reg();self.instruction(format!("{} = load double, ptr {}",num,slot));
            let buf=self.new_reg();self.instruction(format!("{} = call ptr @lisan_num_text(double {})",buf,num));
            let len=self.new_reg();self.instruction(format!("{} = call i64 @strlen(ptr {})",len,buf));
            len
        };
        let acc=self.new_reg();self.instruction(format!("{} = load i64, ptr {}",acc,total_ptr));
        let sum=self.new_reg();self.instruction(format!("{} = add i64 {}, {}",sum,acc,item_len));
        let positive=self.new_reg();self.instruction(format!("{} = icmp ugt i64 {}, 0",positive,mi));
        let extra=self.new_reg();self.instruction(format!("{} = select i1 {}, i64 4, i64 0",extra,positive));
        let total=self.new_reg();self.instruction(format!("{} = add i64 {}, {}",total,sum,extra));
        self.instruction(format!("store i64 {}, ptr {}",total,total_ptr));
        let mnext=self.new_reg();self.instruction(format!("{} = add i64 {}, 1",mnext,mi));
        self.instruction(format!("store i64 {}, ptr {}",mnext,idx_ptr));
        self.branch(&mcond);
        self.label(&mend);
        let need=self.new_reg();self.instruction(format!("{} = load i64, ptr {}",need,total_ptr));
        let buffer=self.new_reg();self.instruction(format!("{} = call ptr @lisan_alloc(i64 {})",buffer,need));
        self.instruction(format!("store i8 0, ptr {}",buffer));
        let glued=self.new_reg();self.instruction(format!("{} = call ptr @strcat(ptr {}, ptr @{})",glued,buffer,open));
        self.instruction(format!("store i64 0, ptr {}",idx_ptr));
        let fcond=self.new_label("lfill.cond");let fbody=self.new_label("lfill.body");let fend=self.new_label("lfill.end");
        self.branch(&fcond);self.label(&fcond);
        let fi=self.new_reg();self.instruction(format!("{} = load i64, ptr {}",fi,idx_ptr));
        let fmore=self.new_reg();self.instruction(format!("{} = icmp ult i64 {}, {}",fmore,fi,count));
        self.instruction(format!("br i1 {}, label %{}, label %{}",fmore,fbody,fend));self.terminated=true;
        self.label(&fbody);
        let not_first=self.new_reg();self.instruction(format!("{} = icmp ugt i64 {}, 0",not_first,fi));
        let sep_label=self.new_label("lfill.sep");let item_label=self.new_label("lfill.item");
        self.instruction(format!("br i1 {}, label %{}, label %{}",not_first,sep_label,item_label));self.terminated=true;
        self.label(&sep_label);
        let glued2=self.new_reg();self.instruction(format!("{} = call ptr @strcat(ptr {}, ptr @{})",glued2,buffer,sep));
        self.branch(&item_label);
        self.label(&item_label);
        if is_text {
            let slot=self.new_reg();self.instruction(format!("{} = getelementptr ptr, ptr {}, i64 {}",slot,data,fi));
            let ptr=self.new_reg();self.instruction(format!("{} = load ptr, ptr {}",ptr,slot));
            let q1=self.new_reg();self.instruction(format!("{} = call ptr @strcat(ptr {}, ptr @{})",q1,buffer,quote));
            let t1=self.new_reg();self.instruction(format!("{} = call ptr @strcat(ptr {}, ptr {})",t1,buffer,ptr));
            let q2=self.new_reg();self.instruction(format!("{} = call ptr @strcat(ptr {}, ptr @{})",q2,buffer,quote));
        } else {
            let slot=self.new_reg();self.instruction(format!("{} = getelementptr double, ptr {}, i64 {}",slot,data,fi));
            let num=self.new_reg();self.instruction(format!("{} = load double, ptr {}",num,slot));
            let tmp=self.new_reg();self.instruction(format!("{} = call ptr @lisan_num_text(double {})",tmp,num));
            let t2=self.new_reg();self.instruction(format!("{} = call ptr @strcat(ptr {}, ptr {})",t2,buffer,tmp));
        }
        let fnext=self.new_reg();self.instruction(format!("{} = add i64 {}, 1",fnext,fi));
        self.instruction(format!("store i64 {}, ptr {}",fnext,idx_ptr));
        self.branch(&fcond);
        self.label(&fend);
        let glued3=self.new_reg();self.instruction(format!("{} = call ptr @strcat(ptr {}, ptr @{})",glued3,buffer,close));
        Ok(Value{ty:Type::Text,operand:buffer})
    }
    fn map_parts(&mut self, map:&Value) -> (String,String,String,String) {
        let cp=self.new_reg();self.instruction(format!("{} = getelementptr %map, ptr {}, i32 0, i32 0",cp,map.operand));
        let count=self.new_reg();self.instruction(format!("{} = load i64, ptr {}",count,cp));
        let kp=self.new_reg();self.instruction(format!("{} = getelementptr %map, ptr {}, i32 0, i32 1",kp,map.operand));
        let keys=self.new_reg();self.instruction(format!("{} = load ptr, ptr {}",keys,kp));
        let vp=self.new_reg();self.instruction(format!("{} = getelementptr %map, ptr {}, i32 0, i32 2",vp,map.operand));
        let values=self.new_reg();self.instruction(format!("{} = load ptr, ptr {}",values,vp));
        (count,keys,values,cp)
    }
    fn map_lookup(&mut self, map:&Value, key:&Value) -> Result<(String,String),String> {
        let (count,keys,values,_)=self.map_parts(map);
        let idx_ptr=self.new_reg();self.entry_alloca(format!("{} = alloca i64",idx_ptr));
        self.instruction(format!("store i64 0, ptr {}",idx_ptr));
        let res_ptr=self.new_reg();self.entry_alloca(format!("{} = alloca i64",res_ptr));
        self.instruction(format!("store i64 -1, ptr {}",res_ptr));
        let cond=self.new_label("map.find");let body=self.new_label("map.find.body");let hit=self.new_label("map.find.hit");let step=self.new_label("map.find.step");let done=self.new_label("map.find.end");
        self.branch(&cond);self.label(&cond);
        let i=self.new_reg();self.instruction(format!("{} = load i64, ptr {}",i,idx_ptr));
        let more=self.new_reg();self.instruction(format!("{} = icmp ult i64 {}, {}",more,i,count));
        self.instruction(format!("br i1 {}, label %{}, label %{}",more,body,done));self.terminated=true;
        self.label(&body);
        let kslot=self.new_reg();self.instruction(format!("{} = getelementptr ptr, ptr {}, i64 {}",kslot,keys,i));
        let kptr=self.new_reg();self.instruction(format!("{} = load ptr, ptr {}",kptr,kslot));
        let cmp=self.new_reg();self.instruction(format!("{} = call i32 @strcmp(ptr {}, ptr {})",cmp,kptr,key.operand));
        let same=self.new_reg();self.instruction(format!("{} = icmp eq i32 {}, 0",same,cmp));
        self.instruction(format!("br i1 {}, label %{}, label %{}",same,hit,step));self.terminated=true;
        self.label(&hit);
        self.instruction(format!("store i64 {}, ptr {}",i,res_ptr));
        self.branch(&done);
        self.label(&step);
        let nxt=self.new_reg();self.instruction(format!("{} = add i64 {}, 1",nxt,i));
        self.instruction(format!("store i64 {}, ptr {}",nxt,idx_ptr));
        self.branch(&cond);
        self.label(&done);
        let found_idx=self.new_reg();self.instruction(format!("{} = load i64, ptr {}",found_idx,res_ptr));
        let found=self.new_reg();self.instruction(format!("{} = icmp sge i64 {}, 0",found,found_idx));
        let safe=self.new_reg();self.instruction(format!("{} = select i1 {}, i64 {}, i64 0",safe,found,found_idx));
        let slot=self.new_reg();self.instruction(format!("{} = getelementptr ptr, ptr {}, i64 {}",slot,values,safe));
        Ok((slot,found))
    }
    fn box_value(&mut self, v:&Value) -> Result<String,String> {
        match v.ty {
            Type::Number=>{let b=self.new_reg();self.instruction(format!("{} = call ptr @lisan_value_num_new(double {})",b,v.operand));Ok(b)},
            Type::Boolean=>{let d=self.new_reg();self.instruction(format!("{} = uitofp i1 {} to double",d,v.operand));let b=self.new_reg();self.instruction(format!("{} = call ptr @lisan_value_num_new(double {})",b,d));Ok(b)},
            Type::Text=>{let b=self.new_reg();self.instruction(format!("{} = call ptr @lisan_value_text_new(ptr {})",b,v.operand));Ok(b)},
            _=>Err("قيم القاموس المدعومة حاليًا أعداد ونصوص فقط في المترجم الأصلي".into()),
        }
    }
    fn fold_literal_builtin(&mut self,name:&str,args:&[Expr])->Option<Value>{
        let mut vals=Vec::new();
        for a in args {
            match a.unwrap_spanned() {
                Expr::Text(t)=>vals.push(crate::runtime::Value::Text(t.clone())),
                Expr::Number(n)=>vals.push(crate::runtime::Value::Number(*n)),
                Expr::Bool(b)=>vals.push(crate::runtime::Value::Bool(*b)),
                _=>return None,
            }
        }
        match crate::runtime::call_builtin(name, vals) {
            Ok(crate::runtime::Value::Text(t))=>{let sym=self.module.intern_text(&t);Some(Value{ty:Type::Text,operand:format!("@{}",sym)})}
            Ok(crate::runtime::Value::Number(n))=>Some(Value{ty:Type::Number,operand:format!("{:.17e}",n)}),
            Ok(crate::runtime::Value::Bool(b))=>Some(Value{ty:Type::Boolean,operand:if b {"true"}else{"false"}.into()}),
            _=>None,
        }
    }
    fn ensure_layout(&mut self, cid:usize, params:&HashMap<String,Type>) -> Result<(),String> {
        if self.module.classes[cid].layout_done { return Ok(()); }
        let mut fields: Vec<(String,Type)>=Vec::new();
        if let Some(p)=self.module.classes[cid].parent {
            self.ensure_layout(p,params)?;
            fields=self.module.classes[p].fields.clone();
        }
        if let Some(ctor)=self.module.classes[cid].ctor.clone() {
            let mut own: Vec<(String,Type)>=Vec::new();
            for st in &ctor.body { collect_self_fields(st,params,&mut own)?; }
            for (n,t) in own { if !fields.iter().any(|(f,_)|f==&n) { fields.push((n,t)); } }
        }
        self.module.classes[cid].fields=fields;
        self.module.classes[cid].layout_done=true;
        let types: Vec<String>=self.module.classes[cid].fields.iter().map(|(_,t)|t.llvm().to_string()).collect();
        let def = if types.is_empty() { format!("%class.{} = type {{ i8 }}",cid) } else { format!("%class.{} = type {{ {} }}",cid,types.join(", ")) };
        self.module.type_defs.push(def);
        Ok(())
    }
    fn instantiate(&mut self, cid:usize, args:&[Expr]) -> Result<Value,String> {
        let mut args: Vec<Expr> = args.to_vec();
        if let Some(c)=self.module.classes[cid].ctor.clone() {
            let want=c.params.len().saturating_sub(1);
            while args.len()<want {
                let idx=args.len();
                match c.defaults.get(idx).and_then(|d| d.clone()) {
                    Some(d)=>args.push(d),
                    None=>break,
                }
            }
        }
        let mut values=Vec::new(); for a in &args {values.push(self.generate_expr(a)?);}
        let arg_types: Vec<Type> = values.iter().map(|v|v.ty).collect();
        let cname=self.module.classes[cid].name.clone();
        {
            let ctor=self.module.classes[cid].ctor.clone().ok_or_else(||format!("الصنف '{}' لا يحتوي على دالة 'بناء'",cname))?;
            if ctor.params.len()-1 != arg_types.len() {return Err(format!("دالة بناء الصنف '{}' تتوقع {} معاملات", cname, ctor.params.len()-1));}
            let mut params: HashMap<String,Type>=HashMap::new();
            for (i,pname) in ctor.params.iter().enumerate() { if i>0 { params.insert(pname.clone(), arg_types[i-1]); } }
            self.ensure_layout(cid,&params)?;
        }
        let fields=self.module.classes[cid].fields.clone();
        let total: i64 = fields.iter().map(|(_,t)| field_size(*t)).sum::<i64>().max(1);
        let inst=self.new_reg(); self.instruction(format!("{} = call ptr @lisan_alloc(i64 {})",inst,total));
        for (i,(_,fty)) in fields.iter().enumerate() {
            let gep=self.new_reg();
            self.instruction(format!("{} = getelementptr %class.{}, ptr {}, i32 0, i32 {}",gep,cid,inst,i));
            self.instruction(format!("store {} {}, ptr {}",fty.llvm(),fty.default_operand(),gep));
        }
        let key=format!("{}::بناء",cname);
        let mut sig=vec![Type::Instance(cid)]; sig.extend(arg_types.iter().copied());
        let (symbol,ret_ty)=self.module.specialize(&key,&sig)?;
        let mut operands=vec![format!("ptr {}",inst)];
        for v in &values {operands.push(format!("{} {}",v.ty.llvm(),v.operand));}
        let out=self.new_reg();
        self.instruction(format!("{} = call {} @{}({})",out,ret_ty.llvm(),symbol,operands.join(", ")));
        Ok(Value{ty:Type::Instance(cid),operand:inst})
    }
    fn generate_expr(&mut self, e:&Expr)->Result<Value,String> {
        match e {
            Expr::Spanned(inner, _, _) => self.generate_expr(inner),
            Expr::Number(n) => {
                if !n.is_finite() {return Err("الأرقام غير المنتهية غير مدعومة".into());}
                Ok(Value { ty:Type::Number, operand:format!("{:.17e}",n) })
            }
            Expr::Bool(v)=>Ok(Value { ty:Type::Boolean,operand:if *v {"true"}else{"false"}.into() }),
            Expr::Text(v)=>{
                let sym=self.module.intern_text(v);
                Ok(Value {ty:Type::Text,operand:format!("@{}",sym)})
            }
            Expr::List(items)=>{
                let mut values:Vec<Value>=Vec::with_capacity(items.len());
                for element in items { values.push(self.generate_expr(element)?); }
                if values.is_empty() { self.build_numeric_list(&values) }
                else if values.iter().all(|v| v.ty==Type::Text) { self.build_text_list(&values) }
                else if values.iter().all(|v| v.ty==Type::Number) { self.build_numeric_list(&values) }
                else { Err("نوع قائمة الحقل غير مدعوم".into()) }
            }
            Expr::Map(pairs)=>{
                let count=pairs.len();
                let slots=(count.max(1))*8;
                let keys=self.new_reg();self.instruction(format!("{} = call ptr @lisan_alloc(i64 {})",keys,slots));
                let values=self.new_reg();self.instruction(format!("{} = call ptr @lisan_alloc(i64 {})",values,slots));
                for (i,(k,vexpr)) in pairs.iter().enumerate(){
                    let key_sym=self.module.intern_text(k);
                    let kslot=self.new_reg();self.instruction(format!("{} = getelementptr ptr, ptr {}, i64 {}",kslot,keys,i));
                    self.instruction(format!("store ptr @{}, ptr {}",key_sym,kslot));
                    let v=self.generate_expr(vexpr)?;
                    let boxed=match v.ty {
                        Type::Number=>{let b=self.new_reg();self.instruction(format!("{} = call ptr @lisan_value_num_new(double {})",b,v.operand));b},
                        Type::Text=>{let b=self.new_reg();self.instruction(format!("{} = call ptr @lisan_value_text_new(ptr {})",b,v.operand));b},
                        Type::NumberList|Type::TextList=>{
                            let tag=if v.ty==Type::NumberList {3} else {4};
                            let slot=self.new_reg();self.entry_alloca(format!("{} = alloca {{ i64, ptr }}",slot));
                            self.instruction(format!("store {{ i64, ptr }} {}, ptr {}",v.operand,slot));
                            let b=self.new_reg();self.instruction(format!("{} = call ptr @lisan_value_list_new(ptr {}, i64 {})",b,slot,tag));b
                        }
                        _=>return Err("قيم القاموس المدعومة حاليًا أعداد ونصوص وقوائم فقط في المترجم الأصلي".into()),
                    };
                    let vslot=self.new_reg();self.instruction(format!("{} = getelementptr ptr, ptr {}, i64 {}",vslot,values,i));
                    self.instruction(format!("store ptr {}, ptr {}",boxed,vslot));
                }
                let map=self.new_reg();self.instruction(format!("{} = call ptr @lisan_alloc(i64 24)",map));
                let c0=self.new_reg();self.instruction(format!("{} = getelementptr %map, ptr {}, i32 0, i32 0",c0,map));
                self.instruction(format!("store i64 {}, ptr {}",count,c0));
                let c1=self.new_reg();self.instruction(format!("{} = getelementptr %map, ptr {}, i32 0, i32 1",c1,map));
                self.instruction(format!("store ptr {}, ptr {}",keys,c1));
                let c2=self.new_reg();self.instruction(format!("{} = getelementptr %map, ptr {}, i32 0, i32 2",c2,map));
                self.instruction(format!("store ptr {}, ptr {}",values,c2));
                Ok(Value{ty:Type::Map,operand:map})
            }
            Expr::Index(target,index)=>{
                let list=self.generate_expr(target)?;
                if list.ty==Type::Map {
                    let key=self.generate_expr(index)?;
                    self.requires(&key,Type::Text,"مفتاح القاموس")?;
                    let (slot,found)=self.map_lookup(&list,&key)?;
                    self.reject_unless(found,"خطأ: المفتاح غير موجود في القاموس");
                    let value=self.new_reg();self.instruction(format!("{} = load ptr, ptr {}",value,slot));
                    return Ok(Value{ty:Type::Dynamic,operand:value});
                }
                if list.ty==Type::Dynamic {
                    // قيمة ديناميكية: قد تكون قائمة أرقام أو نصوص مخزّنة في قاموس.
                    let mut idx=self.generate_expr(index)?;
                    if idx.ty==Type::Dynamic { let n=self.new_reg(); self.instruction(format!("{} = call double @lisan_value_as_num(ptr {})",n,idx.operand)); idx=Value{ty:Type::Number,operand:n}; }
                    self.requires(&idx,Type::Number,"الفهرسة")?;
                    let floor=self.new_reg();self.instruction(format!("{} = call double @llvm.floor.f64(double {})",floor,idx.operand));
                    self.module.intrinsics.insert("floor".into());
                    let is_int=self.new_reg();self.instruction(format!("{} = fcmp oeq double {}, {}",is_int,idx.operand,floor));
                    let positive=self.new_reg();self.instruction(format!("{} = fcmp oge double {}, 0.0",positive,idx.operand));
                    let tag=self.new_reg();self.instruction(format!("{} = load i64, ptr {}",tag,list.operand));
                    let is_num=self.new_reg();self.instruction(format!("{} = icmp eq i64 {}, 3",is_num,tag));
                    let is_txt=self.new_reg();self.instruction(format!("{} = icmp eq i64 {}, 4",is_txt,tag));
                    let is_list=self.new_reg();self.instruction(format!("{} = or i1 {}, {}",is_list,is_num,is_txt));
                    let len=self.new_reg();self.instruction(format!("{} = call i64 @lisan_value_as_list_len(ptr {})",len,list.operand));
                    let data=self.new_reg();self.instruction(format!("{} = call ptr @lisan_value_as_list_data(ptr {})",data,list.operand));
                    let lenf=self.new_reg();self.instruction(format!("{} = uitofp i64 {} to double",lenf,len));
                    let in_range=self.new_reg();self.instruction(format!("{} = fcmp olt double {}, {}",in_range,idx.operand,lenf));
                    let ok_a=self.new_reg();self.instruction(format!("{} = and i1 {}, {}",ok_a,is_int,positive));
                    let ok_b=self.new_reg();self.instruction(format!("{} = and i1 {}, {}",ok_b,ok_a,in_range));
                    let ok=self.new_reg();self.instruction(format!("{} = and i1 {}, {}",ok,ok_b,is_list));
                    self.reject_unless(ok,"خطأ: الفهرسة تتطلب قائمة داخل القاموس وبفهرس صحيح");
                    let pos=self.new_reg();self.instruction(format!("{} = fptoui double {} to i64",pos,idx.operand));
                    let off=self.new_reg();self.instruction(format!("{} = mul i64 {}, 8",off,pos));
                    let ptr2=self.new_reg();self.instruction(format!("{} = getelementptr i8, ptr {}, i64 {}",ptr2,data,off));
                    let as_num=self.new_reg();self.instruction(format!("{} = load double, ptr {}",as_num,ptr2));
                    let as_txt=self.new_reg();self.instruction(format!("{} = load ptr, ptr {}",as_txt,ptr2));
                    let box_n=self.new_reg();self.instruction(format!("{} = call ptr @lisan_value_num_new(double {})",box_n,as_num));
                    let box_t=self.new_reg();self.instruction(format!("{} = call ptr @lisan_value_text_new(ptr {})",box_t,as_txt));
                    let res=self.new_reg();self.instruction(format!("{} = select i1 {}, ptr {}, ptr {}",res,is_num,box_n,box_t));
                    return Ok(Value{ty:Type::Dynamic,operand:res});
                }
                if list.ty!=Type::NumberList && list.ty!=Type::TextList {return Err(format!("الفهرسة تتطلب قائمة، لكن القيمة {}",list.ty.arabic()));}
                let mut idx=self.generate_expr(index)?;
                if idx.ty==Type::Dynamic { let n=self.new_reg(); self.instruction(format!("{} = call double @lisan_value_as_num(ptr {})",n,idx.operand)); idx=Value{ty:Type::Number,operand:n}; }
                if list.ty==Type::NumberList {
                    let addr=self.list_item_ptr_typed(&list,idx,"double")?;
                    let value=self.new_reg();self.instruction(format!("{} = load double, ptr {}",value,addr));
                    Ok(Value{ty:Type::Number,operand:value})
                } else {
                    let addr=self.list_item_ptr_typed(&list,idx,"ptr")?;
                    let value=self.new_reg();self.instruction(format!("{} = load ptr, ptr {}",value,addr));
                    Ok(Value{ty:Type::Text,operand:value})
                }
            }
            Expr::AssignIndex(name,index,rhs)=>{
                let binding=self.lookup(name)?;
                if binding.ty==Type::Map {
                    let mapv=self.new_reg();self.instruction(format!("{} = load ptr, ptr {}",mapv,binding.ptr));
                    let key=self.generate_expr(index)?;
                    self.requires(&key,Type::Text,"مفتاح القاموس")?;
                    let val=self.generate_expr(rhs)?;
                    let boxed=self.box_value(&val)?;
                    let mv=Value{ty:Type::Map,operand:mapv.clone()};
                    let (count,keys,values,_)=self.map_parts(&mv);
                    let (slot,found)=self.map_lookup(&mv,&key)?;
                    let store_label=self.new_label("map.set.store");let grow_label=self.new_label("map.set.grow");let end_label=self.new_label("map.set.end");
                    self.instruction(format!("br i1 {}, label %{}, label %{}",found,store_label,grow_label));self.terminated=true;
                    self.label(&store_label);
                    self.instruction(format!("store ptr {}, ptr {}",boxed,slot));
                    self.branch(&end_label);
                    self.label(&grow_label);
                    let grown=self.new_reg();self.instruction(format!("{} = add i64 {}, 1",grown,count));
                    let bytes=self.new_reg();self.instruction(format!("{} = mul i64 {}, 8",bytes,grown));
                    let keys2=self.new_reg();self.instruction(format!("{} = call ptr @lisan_alloc(i64 {})",keys2,bytes));
                    let values2=self.new_reg();self.instruction(format!("{} = call ptr @lisan_alloc(i64 {})",values2,bytes));
                    let old_bytes=self.new_reg();self.instruction(format!("{} = mul i64 {}, 8",old_bytes,count));
                    self.instruction(format!("call ptr @memcpy(ptr {}, ptr {}, i64 {})",keys2,keys,old_bytes));
                    self.instruction(format!("call ptr @memcpy(ptr {}, ptr {}, i64 {})",values2,values,old_bytes));
                    let kslot=self.new_reg();self.instruction(format!("{} = getelementptr ptr, ptr {}, i64 {}",kslot,keys2,count));
                    self.instruction(format!("store ptr {}, ptr {}",key.operand,kslot));
                    let vslot=self.new_reg();self.instruction(format!("{} = getelementptr ptr, ptr {}, i64 {}",vslot,values2,count));
                    self.instruction(format!("store ptr {}, ptr {}",boxed,vslot));
                    let cp=self.new_reg();self.instruction(format!("{} = getelementptr %map, ptr {}, i32 0, i32 0",cp,mapv));
                    self.instruction(format!("store i64 {}, ptr {}",grown,cp));
                    let kp=self.new_reg();self.instruction(format!("{} = getelementptr %map, ptr {}, i32 0, i32 1",kp,mapv));
                    self.instruction(format!("store ptr {}, ptr {}",keys2,kp));
                    let vp=self.new_reg();self.instruction(format!("{} = getelementptr %map, ptr {}, i32 0, i32 2",vp,mapv));
                    self.instruction(format!("store ptr {}, ptr {}",values2,vp));
                    self.branch(&end_label);
                    self.label(&end_label);
                    return Ok(val);
                }
                if binding.ty!=Type::NumberList{return Err("إسناد الفهرس يتطلب قائمة أرقام أو قاموسًا".into());}
                let list_ptr=self.new_reg();self.instruction(format!("{} = load {{ i64, ptr }}, ptr {}",list_ptr,binding.ptr));
                let idx=self.generate_expr(index)?;
                let addr=self.list_item_ptr(&Value{ty:Type::NumberList,operand:list_ptr},idx)?;
                let val=self.generate_expr(rhs)?;self.requires(&val,Type::Number,"القيمة المسندة إلى القائمة")?;
                self.instruction(format!("store double {}, ptr {}",val.operand,addr));Ok(val)
            }
            Expr::Variable(name)=>{
                let binding=self.lookup(name)?;let reg=self.new_reg();
                self.instruction(format!("{} = load {}, ptr {}",reg,binding.ty.llvm(),binding.ptr));
                Ok(Value {ty:binding.ty,operand:reg})
            }
            Expr::Assign(name, rhs)=>{
                let rhs=self.generate_expr(rhs)?;let binding=self.lookup(name)?;
                self.requires(&rhs,binding.ty,"الإسناد")?;
                self.instruction(format!("store {} {}, ptr {}",binding.ty.llvm(),rhs.operand,binding.ptr));
                Ok(rhs)
            }
            Expr::Unary(op, rhs)=>{
                let rhs=self.generate_expr(rhs)?;
                match op {
                    Op::Negate=>{
                        self.requires(&rhs,Type::Number,"السالب")?;
                        let reg=self.new_reg();self.instruction(format!("{} = fneg double {}",reg,rhs.operand));
                        Ok(Value{ty:Type::Number,operand:reg})
                    }
                    Op::Not=>{
                        self.requires(&rhs,Type::Boolean,"ليس")?;
                        let reg=self.new_reg();self.instruction(format!("{} = xor i1 {}, true",reg,rhs.operand));
                        Ok(Value{ty:Type::Boolean,operand:reg})
                    }
                    _=>Err("عملية أحادية غير مدعومة".into())
                }
            }
            Expr::Binary(left,op,right)=>{
                if matches!(op,Op::And | Op::Or) {
                    let a=self.generate_expr(left)?;
                    self.requires(&a,Type::Boolean,"الربط المنطقي")?;
                    let eval=self.new_label("logic.rhs");let done=self.new_label("logic.end");
                    let skip=if matches!(op,Op::And){"false"}else{"true"};
                    let before=self.new_label("logic.skip");
                    if matches!(op,Op::And){self.instruction(format!("br i1 {}, label %{}, label %{}",a.operand,eval,before));}
                    else {self.instruction(format!("br i1 {}, label %{}, label %{}",a.operand,before,eval));}
                    self.terminated=true;
                    self.label(&before);self.branch(&done);
                    self.label(&eval);
                    let b=self.generate_expr(right)?;
                    self.requires(&b,Type::Boolean,"الربط المنطقي")?;
                    let last_label=self.new_label("logic.value");
                    self.branch(&last_label);
                    self.label(&last_label); self.branch(&done);
                    self.label(&done);
                    let reg=self.new_reg();
                    self.instruction(format!("{} = phi i1 [{}, %{}], [{}, %{}]",reg,skip,before,b.operand,last_label));
                    return Ok(Value{ty:Type::Boolean,operand:reg});
                }
                let mut a=self.generate_expr(left)?;let mut b=self.generate_expr(right)?;
                if matches!(op,Op::Add) && (a.ty==Type::Text||b.ty==Type::Text) {
                    let a=self.convert_to_text(a)?;let b=self.convert_to_text(b)?;
                    let size_a=self.new_reg();self.instruction(format!("{} = call i64 @strlen(ptr {})",size_a,a.operand));
                    let size_b=self.new_reg();self.instruction(format!("{} = call i64 @strlen(ptr {})",size_b,b.operand));
                    let sum=self.new_reg();self.instruction(format!("{} = add i64 {}, {}",sum,size_a,size_b));
                    let length=self.new_reg();self.instruction(format!("{} = add i64 {}, 1",length,sum));
                    let buf=self.new_reg();self.instruction(format!("{} = call ptr @lisan_alloc(i64 {})",buf,length));
                    self.instruction(format!("call ptr @strcpy(ptr {}, ptr {})",buf,a.operand));
                    self.instruction(format!("call ptr @strcat(ptr {}, ptr {})",buf,b.operand));
                    return Ok(Value{ty:Type::Text,operand:buf});
                }
                // القيم المستخرجة من القاموس تُقرأ كنص عند دمج النصوص، وكتعداد في بقية العمليات.
                if a.ty==Type::Dynamic { let n=self.new_reg(); self.instruction(format!("{} = call double @lisan_value_as_num(ptr {})",n,a.operand)); a=Value{ty:Type::Number,operand:n}; }
                if b.ty==Type::Dynamic { let n=self.new_reg(); self.instruction(format!("{} = call double @lisan_value_as_num(ptr {})",n,b.operand)); b=Value{ty:Type::Number,operand:n}; }
                if matches!(op,Op::Equal | Op::NotEqual) && a.ty==Type::Text && b.ty==Type::Text {
                    let cmp=self.new_reg();self.instruction(format!("{} = call i32 @strcmp(ptr {}, ptr {})",cmp,a.operand,b.operand));
                    let out=self.new_reg();let code=if matches!(op,Op::Equal){"eq"}else{"ne"};
                    self.instruction(format!("{} = icmp {} i32 {}, 0",out,code,cmp));
                    return Ok(Value{ty:Type::Boolean,operand:out});
                }
                if matches!(op,Op::In|Op::NotIn) && a.ty==Type::Text && b.ty==Type::Map {
                    let (_slot,found)=self.map_lookup(&b,&a)?;
                    if matches!(op,Op::In) { return Ok(Value{ty:Type::Boolean,operand:found}); }
                    let neg=self.new_reg(); self.instruction(format!("{} = xor i1 {}, true", neg, found));
                    return Ok(Value{ty:Type::Boolean,operand:neg});
                }
                if a.ty!=b.ty {return Err("لا يجوز خلط الأنواع في العملية الثنائية".into())}
                let (cmd,out_ty) = match op {
                    Op::Add if a.ty==Type::Number => ("fadd",Type::Number),
                    Op::Subtract if a.ty==Type::Number => ("fsub",Type::Number),
                    Op::Multiply if a.ty==Type::Number => ("fmul",Type::Number),
                    Op::Divide if a.ty==Type::Number => ("fdiv",Type::Number),
                    Op::Modulo if a.ty==Type::Number => ("frem",Type::Number),
                    Op::Power if a.ty==Type::Number => {
                        let reg=self.new_reg();
                        self.instruction(format!("{} = call double @llvm.pow.f64(double {}, double {})",reg,a.operand,b.operand));
                        self.module.needs_pow=true;
                        return Ok(Value{ty:Type::Number,operand:reg});
                    }
                    Op::Less if a.ty==Type::Number => ("fcmp olt",Type::Boolean),
                    Op::LessEqual if a.ty==Type::Number => ("fcmp ole",Type::Boolean),
                    Op::Greater if a.ty==Type::Number => ("fcmp ogt",Type::Boolean),
                    Op::GreaterEqual if a.ty==Type::Number => ("fcmp oge",Type::Boolean),
                    Op::Equal if a.ty==Type::Number => ("fcmp oeq",Type::Boolean),
                    Op::NotEqual if a.ty==Type::Number => ("fcmp une",Type::Boolean),
                    Op::Equal if a.ty==Type::Boolean => ("icmp eq",Type::Boolean),
                    Op::NotEqual if a.ty==Type::Boolean => ("icmp ne",Type::Boolean),
                    _=>return Err(format!("العملية {:?} على {} غير مدعومة بعد في المترجم الأصلي",op,a.ty.arabic()))
                };
                let reg=self.new_reg();
                self.instruction(format!("{} = {} {} {}, {}",reg,cmd,a.ty.llvm(),a.operand,b.operand));
                Ok(Value{ty:out_ty,operand:reg})
            }
            Expr::Call(name,args)=>{
                if let Some(cid)=self.module.class_index.get(name.as_str()).copied() {
                    if !self.module.functions.contains_key(name.as_str()) { return self.instantiate(cid,args); }
                }
                match name.as_str() {
"\u{623}\u{64a}\u{642}\u{648}\u{646}\u{629}"|"\u{627}\u{64a}\u{642}\u{648}\u{646}\u{629}" if args.len()==1 && matches!(args[0], Expr::Text(_))=>{
let icon_name=match &args[0] { Expr::Text(s)=>s.clone(), _=>unreachable!() };
let svg=crate::ui::get_icon_svg(&icon_name,24,"currentColor");
let sym=self.module.intern_text(&svg);
return Ok(Value{ty:Type::Text,operand:format!("@{}",sym)});
}
                    "طول" if args.len()==1=>{
                        let v=self.generate_expr(&args[0])?;
                        if v.ty==Type::Map {
                            let (count,_,_,_)=self.map_parts(&v);
                            let val=self.new_reg();self.instruction(format!("{} = uitofp i64 {} to double",val,count));
                            return Ok(Value{ty:Type::Number,operand:val});
                        }
                        let length=if v.ty==Type::NumberList || v.ty==Type::TextList {
                            let (len,_)=self.list_length_and_data(&v);len
                        } else if v.ty==Type::Text {
                            let len=self.new_reg();self.instruction(format!("{} = call i64 @lisan_utf8_len(ptr {})",len,v.operand));len
                        } else {return Err("طول تتطلب نصًا أو قائمة أرقام".into())};
                        let val=self.new_reg();self.instruction(format!("{} = uitofp i64 {} to double",val,length));
                        return Ok(Value{ty:Type::Number,operand:val});
                    }
                    "مطلق"|"جذر"|"قرّب"|"قرب"|"أرضية"|"ارضية"|"سقف" if args.len()==1=>{
                        let v=self.generate_expr(&args[0])?;self.requires(&v,Type::Number,"دالة رياضية")?;
                        let intrinsic=match name.as_str(){
                            "مطلق"=>"fabs",
                            "جذر"=>"sqrt",
                            "أرضية"|"ارضية"=>"floor",
                            "سقف"=>"ceil",
                            _=>"round"
                        };
                        if intrinsic=="sqrt" {
                            let valid=self.new_reg();self.instruction(format!("{} = fcmp oge double {}, 0.0",valid,v.operand));
                            self.reject_unless(valid,"خطأ: الجذر التربيعي لعدد سالب غير مدعوم");
                        }
                        let reg=self.new_reg();self.instruction(format!("{} = call double @llvm.{}.f64(double {})",reg,intrinsic,v.operand));
                        self.module.intrinsics.insert(intrinsic.into());
                        return Ok(Value{ty:Type::Number,operand:reg});
                    }
                    "قوة" if args.len()==2=>{
                        let base=self.generate_expr(&args[0])?;self.requires(&base,Type::Number,"الأساس")?;
                        let exp=self.generate_expr(&args[1])?;self.requires(&exp,Type::Number,"الأس")?;
                        let reg=self.new_reg();
                        self.instruction(format!("{} = call double @llvm.pow.f64(double {}, double {})",reg,base.operand,exp.operand));
                        self.module.needs_pow = true;
                        return Ok(Value{ty:Type::Number,operand:reg});
                    }
                    "مدى" if (1..=3).contains(&args.len())=>{
                        let mut params=Vec::new();
                        if args.len()==1 {
                            let single=self.generate_expr(&args[0])?;
                            if single.ty==Type::NumberList {
                                let (len,data)=self.list_length_and_data(&single);
                                let mn=self.new_reg();self.entry_alloca(format!("{} = alloca double",mn));
                                let mx=self.new_reg();self.entry_alloca(format!("{} = alloca double",mx));
                                let ix=self.new_reg();self.entry_alloca(format!("{} = alloca i64",ix));
                                let res=self.new_reg();self.entry_alloca(format!("{} = alloca double",res));
                                self.instruction(format!("store double 0.0, ptr {}",res));
                                let empty=self.new_reg();self.instruction(format!("{} = icmp eq i64 {}, 0",empty,len));
                                let body=self.new_label("rng.body");let loop_l=self.new_label("rng.loop");let fin=self.new_label("rng.fin");
                                self.instruction(format!("br i1 {}, label %{}, label %{}",empty,fin,body));self.terminated=true;
                                self.label(&body);
                                let f0=self.new_reg();self.instruction(format!("{} = load double, ptr {}",f0,data));
                                self.instruction(format!("store double {}, ptr {}",f0,mn));
                                self.instruction(format!("store double {}, ptr {}",f0,mx));
                                self.instruction(format!("store i64 0, ptr {}",ix));
                                self.branch(&loop_l);
                                self.label(&loop_l);
                                let i=self.new_reg();self.instruction(format!("{} = load i64, ptr {}",i,ix));
                                let over=self.new_reg();self.instruction(format!("{} = icmp uge i64 {}, {}",over,i,len));
                                let step_l=self.new_label("rng.step");
                                self.instruction(format!("br i1 {}, label %{}, label %{}",over,fin,step_l));self.terminated=true;
                                self.label(&step_l);
                                let p=self.new_reg();self.instruction(format!("{} = getelementptr double, ptr {}, i64 {}",p,data,i));
                                let val=self.new_reg();self.instruction(format!("{} = load double, ptr {}",val,p));
                                let cmin=self.new_reg();self.instruction(format!("{} = load double, ptr {}",cmin,mn));
                                let cmax=self.new_reg();self.instruction(format!("{} = load double, ptr {}",cmax,mx));
                                let ltm=self.new_reg();self.instruction(format!("{} = fcmp olt double {}, {}",ltm,val,cmin));
                                let newmin=self.new_reg();self.instruction(format!("{} = select i1 {}, double {}, double {}",newmin,ltm,val,cmin));
                                self.instruction(format!("store double {}, ptr {}",newmin,mn));
                                let gtm=self.new_reg();self.instruction(format!("{} = fcmp ogt double {}, {}",gtm,val,cmax));
                                let newmax=self.new_reg();self.instruction(format!("{} = select i1 {}, double {}, double {}",newmax,gtm,val,cmax));
                                self.instruction(format!("store double {}, ptr {}",newmax,mx));
                                let i1=self.new_reg();self.instruction(format!("{} = add i64 {}, 1",i1,i));
                                self.instruction(format!("store i64 {}, ptr {}",i1,ix));
                                self.branch(&loop_l);
                                self.label(&fin);
                                let fmin=self.new_reg();self.instruction(format!("{} = load double, ptr {}",fmin,mn));
                                let fmax=self.new_reg();self.instruction(format!("{} = load double, ptr {}",fmax,mx));
                                let span=self.new_reg();self.instruction(format!("{} = fsub double {}, {}",span,fmax,fmin));
                                let out=self.new_reg();self.instruction(format!("{} = select i1 {}, double 0.0, double {}",out,empty,span));
                                return Ok(Value{ty:Type::Number,operand:out});
                            }
                            self.requires(&single,Type::Number,"معامل مدى")?;
                            params.push(single.operand);
                        } else {
                            for arg in args {let v=self.generate_expr(arg)?;self.requires(&v,Type::Number,"معامل مدى")?;params.push(v.operand);}
                        }
                        let (start,end,step)=match params.len(){1=>("0.0".to_string(),params[0].clone(),"1.0".to_string()),2=>(params[0].clone(),params[1].clone(),"1.0".to_string()),_=>(params[0].clone(),params[1].clone(),params[2].clone())};
                        let step_good=self.new_reg();self.instruction(format!("{} = fcmp une double {}, 0.0",step_good,step));
                        self.reject_unless(step_good,"خطأ: خطوة مدى لا يجوز أن تكون صفرًا");
                        let diff=self.new_reg();self.instruction(format!("{} = fsub double {}, {}",diff,end,start));
                        let quot=self.new_reg();self.instruction(format!("{} = fdiv double {}, {}",quot,diff,step));
                        let ceiled=self.new_reg();self.instruction(format!("{} = call double @llvm.ceil.f64(double {})",ceiled,quot));
                        self.module.intrinsics.insert("ceil".into());
                        let positive=self.new_reg();self.instruction(format!("{} = fcmp ogt double {}, 0.0",positive,ceiled));
                        let count_f=self.new_reg();self.instruction(format!("{} = select i1 {}, double {}, double 0.0",count_f,positive,ceiled));
                        let count=self.new_reg();self.instruction(format!("{} = fptoui double {} to i64",count,count_f));
                        let slots=self.new_reg();self.instruction(format!("{} = icmp ugt i64 {}, 0",slots,count));
                        let capacity=self.new_reg();self.instruction(format!("{} = select i1 {}, i64 {}, i64 1",capacity,slots,count));
                        let bytes=self.new_reg();self.instruction(format!("{} = mul i64 {}, 8",bytes,capacity));
                        let data=self.new_reg();self.instruction(format!("{} = call ptr @lisan_alloc(i64 {})",data,bytes));
                        let idx_ptr=self.new_reg();self.entry_alloca(format!("{} = alloca i64",idx_ptr));
                        self.instruction(format!("store i64 0, ptr {}",idx_ptr));
                        let cond=self.new_label("rangev.cond");let body=self.new_label("rangev.body");let done=self.new_label("rangev.end");
                        self.branch(&cond);self.label(&cond);
                        let cur=self.new_reg();self.instruction(format!("{} = load i64, ptr {}",cur,idx_ptr));
                        let test=self.new_reg();self.instruction(format!("{} = icmp ult i64 {}, {}",test,cur,count));
                        self.instruction(format!("br i1 {}, label %{}, label %{}",test,body,done));self.terminated=true;
                        self.label(&body);
                        let cur_f=self.new_reg();self.instruction(format!("{} = uitofp i64 {} to double",cur_f,cur));
                        let scaled=self.new_reg();self.instruction(format!("{} = fmul double {}, {}",scaled,cur_f,step));
                        let item=self.new_reg();self.instruction(format!("{} = fadd double {}, {}",item,start,scaled));
                        let slot=self.new_reg();self.instruction(format!("{} = getelementptr double, ptr {}, i64 {}",slot,data,cur));
                        self.instruction(format!("store double {}, ptr {}",item,slot));
                        let next=self.new_reg();self.instruction(format!("{} = add i64 {}, 1",next,cur));
                        self.instruction(format!("store i64 {}, ptr {}",next,idx_ptr));
                        self.branch(&cond);self.label(&done);
                        let first=self.new_reg();self.instruction(format!("{} = insertvalue {{ i64, ptr }} poison, i64 {}, 0",first,count));
                        let built=self.new_reg();self.instruction(format!("{} = insertvalue {{ i64, ptr }} {}, ptr {}, 1",built,first,data));
                        return Ok(Value{ty:Type::NumberList,operand:built});
                    }
                    "قسّم"|"قسم" if args.len()==2=>{
                        let text=self.generate_expr(&args[0])?;self.requires(&text,Type::Text,"قسّم")?;
                        let sep=self.generate_expr(&args[1])?;self.requires(&sep,Type::Text,"قسّم")?;
                        let sep_len=self.new_reg();self.instruction(format!("{} = call i64 @strlen(ptr {})",sep_len,sep.operand));
                        let sep_ok=self.new_reg();self.instruction(format!("{} = icmp ugt i64 {}, 0",sep_ok,sep_len));
                        self.reject_unless(sep_ok,"خطأ: فاصل قسّم لا يجوز أن يكون فارغًا");
                        let count_ptr=self.new_reg();self.entry_alloca(format!("{} = alloca i64",count_ptr));
                        self.instruction(format!("store i64 1, ptr {}",count_ptr));
                        let cursor_ptr=self.new_reg();self.entry_alloca(format!("{} = alloca ptr",cursor_ptr));
                        self.instruction(format!("store ptr {}, ptr {}",text.operand,cursor_ptr));
                        let ccond=self.new_label("split.count");let cstep=self.new_label("split.step");let calloc=self.new_label("split.alloc");
                        self.branch(&ccond);self.label(&ccond);
                        let cur=self.new_reg();self.instruction(format!("{} = load ptr, ptr {}",cur,cursor_ptr));
                        let hit=self.new_reg();self.instruction(format!("{} = call ptr @strstr(ptr {}, ptr {})",hit,cur,sep.operand));
                        let miss=self.new_reg();self.instruction(format!("{} = icmp eq ptr {}, null",miss,hit));
                        self.instruction(format!("br i1 {}, label %{}, label %{}",miss,calloc,cstep));self.terminated=true;
                        self.label(&cstep);
                        let old=self.new_reg();self.instruction(format!("{} = load i64, ptr {}",old,count_ptr));
                        let inc=self.new_reg();self.instruction(format!("{} = add i64 {}, 1",inc,old));
                        self.instruction(format!("store i64 {}, ptr {}",inc,count_ptr));
                        let next=self.new_reg();self.instruction(format!("{} = getelementptr i8, ptr {}, i64 {}",next,hit,sep_len));
                        self.instruction(format!("store ptr {}, ptr {}",next,cursor_ptr));
                        self.branch(&ccond);
                        self.label(&calloc);
                        let pieces=self.new_reg();self.instruction(format!("{} = load i64, ptr {}",pieces,count_ptr));
                        let arr_bytes=self.new_reg();self.instruction(format!("{} = mul i64 {}, 8",arr_bytes,pieces));
                        let arr=self.new_reg();self.instruction(format!("{} = call ptr @lisan_alloc(i64 {})",arr,arr_bytes));
                        self.instruction(format!("store ptr {}, ptr {}",text.operand,cursor_ptr));
                        let idx_ptr=self.new_reg();self.entry_alloca(format!("{} = alloca i64",idx_ptr));
                        self.instruction(format!("store i64 0, ptr {}",idx_ptr));
                        let fcond=self.new_label("split.fill");let fbody=self.new_label("split.fill.body");let fend=self.new_label("split.fill.end");
                        self.branch(&fcond);self.label(&fcond);
                        let slot_index=self.new_reg();self.instruction(format!("{} = load i64, ptr {}",slot_index,idx_ptr));
                        let more=self.new_reg();self.instruction(format!("{} = icmp ult i64 {}, {}",more,slot_index,pieces));
                        self.instruction(format!("br i1 {}, label %{}, label %{}",more,fbody,fend));self.terminated=true;
                        self.label(&fbody);
                        let start=self.new_reg();self.instruction(format!("{} = load ptr, ptr {}",start,cursor_ptr));
                        let found=self.new_reg();self.instruction(format!("{} = call ptr @strstr(ptr {}, ptr {})",found,start,sep.operand));
                        let tail=self.new_reg();self.instruction(format!("{} = icmp eq ptr {}, null",tail,found));
                        let start_int=self.new_reg();self.instruction(format!("{} = ptrtoint ptr {} to i64",start_int,start));
                        let found_int=self.new_reg();self.instruction(format!("{} = ptrtoint ptr {} to i64",found_int,found));
                        let span=self.new_reg();self.instruction(format!("{} = sub i64 {}, {}",span,found_int,start_int));
                        let whole=self.new_reg();self.instruction(format!("{} = call i64 @strlen(ptr {})",whole,start));
                        let piece_len=self.new_reg();self.instruction(format!("{} = select i1 {}, i64 {}, i64 {}",piece_len,tail,whole,span));
                        let room=self.new_reg();self.instruction(format!("{} = add i64 {}, 1",room,piece_len));
                        let buf=self.new_reg();self.instruction(format!("{} = call ptr @lisan_alloc(i64 {})",buf,room));
                        self.instruction(format!("call ptr @memcpy(ptr {}, ptr {}, i64 {})",buf,start,piece_len));
                        let stop=self.new_reg();self.instruction(format!("{} = getelementptr i8, ptr {}, i64 {}",stop,buf,piece_len));
                        self.instruction(format!("store i8 0, ptr {}",stop));
                        let slot=self.new_reg();self.instruction(format!("{} = getelementptr ptr, ptr {}, i64 {}",slot,arr,slot_index));
                        self.instruction(format!("store ptr {}, ptr {}",buf,slot));
                        let advanced=self.new_reg();self.instruction(format!("{} = getelementptr i8, ptr {}, i64 {}",advanced,found,sep_len));
                        let moved=self.new_reg();self.instruction(format!("{} = select i1 {}, ptr {}, ptr {}",moved,tail,found,advanced));
                        self.instruction(format!("store ptr {}, ptr {}",moved,cursor_ptr));
                        let bumped=self.new_reg();self.instruction(format!("{} = add i64 {}, 1",bumped,slot_index));
                        self.instruction(format!("store i64 {}, ptr {}",bumped,idx_ptr));
                        self.branch(&fcond);
                        self.label(&fend);
                        let first=self.new_reg();self.instruction(format!("{} = insertvalue {{ i64, ptr }} poison, i64 {}, 0",first,pieces));
                        let built=self.new_reg();self.instruction(format!("{} = insertvalue {{ i64, ptr }} {}, ptr {}, 1",built,first,arr));
                        return Ok(Value{ty:Type::TextList,operand:built});
                    }
                    "مجموع" if args.len()==1=>{
                        let list=self.generate_expr(&args[0])?;
                        self.requires(&list,Type::NumberList,"مجموع")?;
                        let (length,data)=self.list_length_and_data(&list);
                        let sum_ptr=self.new_reg();self.entry_alloca(format!("{} = alloca double",sum_ptr));
                        self.instruction(format!("store double 0.0, ptr {}",sum_ptr));
                        let idx_ptr=self.new_reg();self.entry_alloca(format!("{} = alloca i64",idx_ptr));
                        self.instruction(format!("store i64 0, ptr {}",idx_ptr));
                        let cond=self.new_label("sum.cond");
                        let body=self.new_label("sum.body");
                        let end=self.new_label("sum.end");
                        self.branch(&cond);self.label(&cond);
                        let cur_idx=self.new_reg();self.instruction(format!("{} = load i64, ptr {}",cur_idx,idx_ptr));
                        let cmp=self.new_reg();self.instruction(format!("{} = icmp ult i64 {}, {}",cmp,cur_idx,length));
                        self.instruction(format!("br i1 {}, label %{}, label %{}",cmp,body,end));self.terminated=true;
                        self.label(&body);
                        let gep=self.new_reg();self.instruction(format!("{} = getelementptr double, ptr {}, i64 {}",gep,data,cur_idx));
                        let elem=self.new_reg();self.instruction(format!("{} = load double, ptr {}",elem,gep));
                        let cur_sum=self.new_reg();self.instruction(format!("{} = load double, ptr {}",cur_sum,sum_ptr));
                        let next_sum=self.new_reg();self.instruction(format!("{} = fadd double {}, {}",next_sum,cur_sum,elem));
                        self.instruction(format!("store double {}, ptr {}",next_sum,sum_ptr));
                        let next_idx=self.new_reg();self.instruction(format!("{} = add i64 {}, 1",next_idx,cur_idx));
                        self.instruction(format!("store i64 {}, ptr {}",next_idx,idx_ptr));
                        self.branch(&cond);self.label(&end);
                        let res=self.new_reg();self.instruction(format!("{} = load double, ptr {}",res,sum_ptr));
                        return Ok(Value{ty:Type::Number,operand:res});
                    }
                    "انحراف_معياري" if args.len()==1=>{
                        let list=self.generate_expr(&args[0])?;
                        self.requires(&list,Type::NumberList,"انحراف_معياري")?;
                        let (length,data)=self.list_length_and_data(&list);
                        let non_empty=self.new_reg();self.instruction(format!("{} = icmp ugt i64 {}, 0",non_empty,length));
                        self.reject_unless(non_empty,"خطأ: لا يمكن حساب الانحراف المعياري لقائمة فارغة");
                        let sum_ptr=self.new_reg();self.entry_alloca(format!("{} = alloca double",sum_ptr));
                        self.instruction(format!("store double 0.0, ptr {}",sum_ptr));
                        let i1=self.new_reg();self.entry_alloca(format!("{} = alloca i64",i1));
                        self.instruction(format!("store i64 0, ptr {}",i1));
                        let c1=self.new_label("sd.c1");let b1=self.new_label("sd.b1");let e1=self.new_label("sd.e1");
                        self.branch(&c1);self.label(&c1);
                        let ix1=self.new_reg();self.instruction(format!("{} = load i64, ptr {}",ix1,i1));
                        let cmp1=self.new_reg();self.instruction(format!("{} = icmp ult i64 {}, {}",cmp1,ix1,length));
                        self.instruction(format!("br i1 {}, label %{}, label %{}",cmp1,b1,e1));self.terminated=true;
                        self.label(&b1);
                        let g1=self.new_reg();self.instruction(format!("{} = getelementptr double, ptr {}, i64 {}",g1,data,ix1));
                        let el1=self.new_reg();self.instruction(format!("{} = load double, ptr {}",el1,g1));
                        let s0=self.new_reg();self.instruction(format!("{} = load double, ptr {}",s0,sum_ptr));
                        let s1=self.new_reg();self.instruction(format!("{} = fadd double {}, {}",s1,s0,el1));
                        self.instruction(format!("store double {}, ptr {}",s1,sum_ptr));
                        let n1=self.new_reg();self.instruction(format!("{} = add i64 {}, 1",n1,ix1));
                        self.instruction(format!("store i64 {}, ptr {}",n1,i1));
                        self.branch(&c1);
                        self.label(&e1);
                        let total=self.new_reg();self.instruction(format!("{} = load double, ptr {}",total,sum_ptr));
                        let lenf=self.new_reg();self.instruction(format!("{} = uitofp i64 {} to double",lenf,length));
                        let mean=self.new_reg();self.instruction(format!("{} = fdiv double {}, {}",mean,total,lenf));
                        let ss_ptr=self.new_reg();self.entry_alloca(format!("{} = alloca double",ss_ptr));
                        self.instruction(format!("store double 0.0, ptr {}",ss_ptr));
                        let i2=self.new_reg();self.entry_alloca(format!("{} = alloca i64",i2));
                        self.instruction(format!("store i64 0, ptr {}",i2));
                        let c2=self.new_label("sd.c2");let b2=self.new_label("sd.b2");let e2=self.new_label("sd.e2");
                        self.branch(&c2);self.label(&c2);
                        let ix2=self.new_reg();self.instruction(format!("{} = load i64, ptr {}",ix2,i2));
                        let cmp2=self.new_reg();self.instruction(format!("{} = icmp ult i64 {}, {}",cmp2,ix2,length));
                        self.instruction(format!("br i1 {}, label %{}, label %{}",cmp2,b2,e2));self.terminated=true;
                        self.label(&b2);
                        let g2=self.new_reg();self.instruction(format!("{} = getelementptr double, ptr {}, i64 {}",g2,data,ix2));
                        let el2=self.new_reg();self.instruction(format!("{} = load double, ptr {}",el2,g2));
                        let dev=self.new_reg();self.instruction(format!("{} = fsub double {}, {}",dev,el2,mean));
                        let dev2=self.new_reg();self.instruction(format!("{} = fmul double {}, {}",dev2,dev,dev));
                        let q0=self.new_reg();self.instruction(format!("{} = load double, ptr {}",q0,ss_ptr));
                        let q1=self.new_reg();self.instruction(format!("{} = fadd double {}, {}",q1,q0,dev2));
                        self.instruction(format!("store double {}, ptr {}",q1,ss_ptr));
                        let n2=self.new_reg();self.instruction(format!("{} = add i64 {}, 1",n2,ix2));
                        self.instruction(format!("store i64 {}, ptr {}",n2,i2));
                        self.branch(&c2);
                        self.label(&e2);
                        let ss=self.new_reg();self.instruction(format!("{} = load double, ptr {}",ss,ss_ptr));
                        let two=self.new_reg();self.instruction(format!("{} = icmp ugt i64 {}, 1",two,length));
                        self.reject_unless(two,"خطأ: الانحراف المعياري يتطلب عنصرين على الأقل");
                        let nm1=self.new_reg();self.instruction(format!("{} = fsub double {}, 1.0",nm1,lenf));
                        let variance=self.new_reg();self.instruction(format!("{} = fdiv double {}, {}",variance,ss,nm1));
                        self.module.intrinsics.insert("sqrt".into());
                        let sd=self.new_reg();self.instruction(format!("{} = call double @llvm.sqrt.f64(double {})",sd,variance));
                        return Ok(Value{ty:Type::Number,operand:sd});
                    }
                    "ارتباط" if args.len()==2=>{
                        let a=self.generate_expr(&args[0])?;
                        let b=self.generate_expr(&args[1])?;
                        self.requires(&a,Type::NumberList,"ارتباط")?;
                        self.requires(&b,Type::NumberList,"ارتباط")?;
                        let (la,da)=self.list_length_and_data(&a);
                        let (lb,db)=self.list_length_and_data(&b);
                        let same=self.new_reg();self.instruction(format!("{} = icmp eq i64 {}, {}",same,la,lb));
                        self.reject_unless(same,"خطأ: ارتباط تتطلب قائمتين بنفس الطول");
                        let non_empty=self.new_reg();self.instruction(format!("{} = icmp ugt i64 {}, 0",non_empty,la));
                        self.reject_unless(non_empty,"خطأ: لا يمكن حساب الارتباط لقائمة فارغة");
                        let sx=self.new_reg();self.entry_alloca(format!("{} = alloca double",sx));
                        let sy=self.new_reg();self.entry_alloca(format!("{} = alloca double",sy));
                        self.instruction(format!("store double 0.0, ptr {}",sx));
                        self.instruction(format!("store double 0.0, ptr {}",sy));
                        let i1=self.new_reg();self.entry_alloca(format!("{} = alloca i64",i1));
                        self.instruction(format!("store i64 0, ptr {}",i1));
                        let c1=self.new_label("co.c1");let b1=self.new_label("co.b1");let e1=self.new_label("co.e1");
                        self.branch(&c1);self.label(&c1);
                        let ix1=self.new_reg();self.instruction(format!("{} = load i64, ptr {}",ix1,i1));
                        let cmp1=self.new_reg();self.instruction(format!("{} = icmp ult i64 {}, {}",cmp1,ix1,la));
                        self.instruction(format!("br i1 {}, label %{}, label %{}",cmp1,b1,e1));self.terminated=true;
                        self.label(&b1);
                        let p1=self.new_reg();self.instruction(format!("{} = getelementptr double, ptr {}, i64 {}",p1,da,ix1));
                        let v1=self.new_reg();self.instruction(format!("{} = load double, ptr {}",v1,p1));
                        let p2=self.new_reg();self.instruction(format!("{} = getelementptr double, ptr {}, i64 {}",p2,db,ix1));
                        let v2=self.new_reg();self.instruction(format!("{} = load double, ptr {}",v2,p2));
                        let a0=self.new_reg();self.instruction(format!("{} = load double, ptr {}",a0,sx));
                        let a1=self.new_reg();self.instruction(format!("{} = fadd double {}, {}",a1,a0,v1));
                        self.instruction(format!("store double {}, ptr {}",a1,sx));
                        let b0=self.new_reg();self.instruction(format!("{} = load double, ptr {}",b0,sy));
                        let b1r=self.new_reg();self.instruction(format!("{} = fadd double {}, {}",b1r,b0,v2));
                        self.instruction(format!("store double {}, ptr {}",b1r,sy));
                        let n1=self.new_reg();self.instruction(format!("{} = add i64 {}, 1",n1,ix1));
                        self.instruction(format!("store i64 {}, ptr {}",n1,i1));
                        self.branch(&c1);
                        self.label(&e1);
                        let ta=self.new_reg();self.instruction(format!("{} = load double, ptr {}",ta,sx));
                        let tb=self.new_reg();self.instruction(format!("{} = load double, ptr {}",tb,sy));
                        let lenf=self.new_reg();self.instruction(format!("{} = uitofp i64 {} to double",lenf,la));
                        let mx=self.new_reg();self.instruction(format!("{} = fdiv double {}, {}",mx,ta,lenf));
                        let my=self.new_reg();self.instruction(format!("{} = fdiv double {}, {}",my,tb,lenf));
                        let sxy=self.new_reg();self.entry_alloca(format!("{} = alloca double",sxy));
                        let sxx=self.new_reg();self.entry_alloca(format!("{} = alloca double",sxx));
                        let syy=self.new_reg();self.entry_alloca(format!("{} = alloca double",syy));
                        self.instruction(format!("store double 0.0, ptr {}",sxy));
                        self.instruction(format!("store double 0.0, ptr {}",sxx));
                        self.instruction(format!("store double 0.0, ptr {}",syy));
                        let i2=self.new_reg();self.entry_alloca(format!("{} = alloca i64",i2));
                        self.instruction(format!("store i64 0, ptr {}",i2));
                        let c2=self.new_label("co.c2");let b2=self.new_label("co.b2");let e2=self.new_label("co.e2");
                        self.branch(&c2);self.label(&c2);
                        let ix2=self.new_reg();self.instruction(format!("{} = load i64, ptr {}",ix2,i2));
                        let cmp2=self.new_reg();self.instruction(format!("{} = icmp ult i64 {}, {}",cmp2,ix2,la));
                        self.instruction(format!("br i1 {}, label %{}, label %{}",cmp2,b2,e2));self.terminated=true;
                        self.label(&b2);
                        let q1=self.new_reg();self.instruction(format!("{} = getelementptr double, ptr {}, i64 {}",q1,da,ix2));
                        let w1=self.new_reg();self.instruction(format!("{} = load double, ptr {}",w1,q1));
                        let q2=self.new_reg();self.instruction(format!("{} = getelementptr double, ptr {}, i64 {}",q2,db,ix2));
                        let w2=self.new_reg();self.instruction(format!("{} = load double, ptr {}",w2,q2));
                        let dx=self.new_reg();self.instruction(format!("{} = fsub double {}, {}",dx,w1,mx));
                        let dy=self.new_reg();self.instruction(format!("{} = fsub double {}, {}",dy,w2,my));
                        let pr=self.new_reg();self.instruction(format!("{} = fmul double {}, {}",pr,dx,dy));
                        let qx=self.new_reg();self.instruction(format!("{} = fmul double {}, {}",qx,dx,dx));
                        let qy=self.new_reg();self.instruction(format!("{} = fmul double {}, {}",qy,dy,dy));
                        let cxy=self.new_reg();self.instruction(format!("{} = load double, ptr {}",cxy,sxy));
                        let nxy=self.new_reg();self.instruction(format!("{} = fadd double {}, {}",nxy,cxy,pr));
                        self.instruction(format!("store double {}, ptr {}",nxy,sxy));
                        let cxx=self.new_reg();self.instruction(format!("{} = load double, ptr {}",cxx,sxx));
                        let nxx=self.new_reg();self.instruction(format!("{} = fadd double {}, {}",nxx,cxx,qx));
                        self.instruction(format!("store double {}, ptr {}",nxx,sxx));
                        let cyy=self.new_reg();self.instruction(format!("{} = load double, ptr {}",cyy,syy));
                        let nyy=self.new_reg();self.instruction(format!("{} = fadd double {}, {}",nyy,cyy,qy));
                        self.instruction(format!("store double {}, ptr {}",nyy,syy));
                        let n2=self.new_reg();self.instruction(format!("{} = add i64 {}, 1",n2,ix2));
                        self.instruction(format!("store i64 {}, ptr {}",n2,i2));
                        self.branch(&c2);
                        self.label(&e2);
                        let fxy=self.new_reg();self.instruction(format!("{} = load double, ptr {}",fxy,sxy));
                        let fxx=self.new_reg();self.instruction(format!("{} = load double, ptr {}",fxx,sxx));
                        let fyy=self.new_reg();self.instruction(format!("{} = load double, ptr {}",fyy,syy));
                        let den2=self.new_reg();self.instruction(format!("{} = fmul double {}, {}",den2,fxx,fyy));
                        self.module.intrinsics.insert("sqrt".into());
                        let den=self.new_reg();self.instruction(format!("{} = call double @llvm.sqrt.f64(double {})",den,den2));
                        let zero=self.new_reg();self.instruction(format!("{} = fcmp oeq double {}, 0.0",zero,den));
                        let safe=self.new_reg();self.instruction(format!("{} = select i1 {}, double 1.0, double {}",safe,zero,den));
                        let rr=self.new_reg();self.instruction(format!("{} = fdiv double {}, {}",rr,fxy,safe));
                        let out=self.new_reg();self.instruction(format!("{} = select i1 {}, double 0.0, double {}",out,zero,rr));
                        return Ok(Value{ty:Type::Number,operand:out});
                    }
                    "متوسط" if args.len()==1=>{
                        let list=self.generate_expr(&args[0])?;
                        self.requires(&list,Type::NumberList,"متوسط")?;
                        let (length,data)=self.list_length_and_data(&list);
                        let is_non_empty=self.new_reg();self.instruction(format!("{} = icmp ugt i64 {}, 0",is_non_empty,length));
                        self.reject_unless(is_non_empty,"خطأ: لا يمكن حساب متوسط قائمة فارغة");
                        let sum_ptr=self.new_reg();self.entry_alloca(format!("{} = alloca double",sum_ptr));
                        self.instruction(format!("store double 0.0, ptr {}",sum_ptr));
                        let idx_ptr=self.new_reg();self.entry_alloca(format!("{} = alloca i64",idx_ptr));
                        self.instruction(format!("store i64 0, ptr {}",idx_ptr));
                        let cond=self.new_label("avg.cond");
                        let body=self.new_label("avg.body");
                        let end=self.new_label("avg.end");
                        self.branch(&cond);self.label(&cond);
                        let cur_idx=self.new_reg();self.instruction(format!("{} = load i64, ptr {}",cur_idx,idx_ptr));
                        let cmp=self.new_reg();self.instruction(format!("{} = icmp ult i64 {}, {}",cmp,cur_idx,length));
                        self.instruction(format!("br i1 {}, label %{}, label %{}",cmp,body,end));self.terminated=true;
                        self.label(&body);
                        let gep=self.new_reg();self.instruction(format!("{} = getelementptr double, ptr {}, i64 {}",gep,data,cur_idx));
                        let elem=self.new_reg();self.instruction(format!("{} = load double, ptr {}",elem,gep));
                        let cur_sum=self.new_reg();self.instruction(format!("{} = load double, ptr {}",cur_sum,sum_ptr));
                        let next_sum=self.new_reg();self.instruction(format!("{} = fadd double {}, {}",next_sum,cur_sum,elem));
                        self.instruction(format!("store double {}, ptr {}",next_sum,sum_ptr));
                        let next_idx=self.new_reg();self.instruction(format!("{} = add i64 {}, 1",next_idx,cur_idx));
                        self.instruction(format!("store i64 {}, ptr {}",next_idx,idx_ptr));
                        self.branch(&cond);self.label(&end);
                        let res_sum=self.new_reg();self.instruction(format!("{} = load double, ptr {}",res_sum,sum_ptr));
                        let len_float=self.new_reg();self.instruction(format!("{} = uitofp i64 {} to double",len_float,length));
                        let avg=self.new_reg();self.instruction(format!("{} = fdiv double {}, {}",avg,res_sum,len_float));
                        return Ok(Value{ty:Type::Number,operand:avg});
                    }
                    "أدنى"|"ادنى"|"أعلى"|"اعلى" if args.len()==2=>{
                        let a=self.generate_expr(&args[0])?;let b=self.generate_expr(&args[1])?;
                        self.requires(&a,Type::Number,"المقارنة")?;self.requires(&b,Type::Number,"المقارنة")?;
                        let cmp=self.new_reg();let op=if name=="أدنى"||name=="ادنى"{"olt"}else{"ogt"};
                        self.instruction(format!("{} = fcmp {} double {}, {}",cmp,op,a.operand,b.operand));
                        let reg=self.new_reg();self.instruction(format!("{} = select i1 {}, double {}, double {}",reg,cmp,a.operand,b.operand));
                        return Ok(Value{ty:Type::Number,operand:reg});
                    }
                    "تحقق" if args.len()==1=>{
                        let v=self.generate_expr(&args[0])?;self.requires(&v,Type::Boolean,"تحقق")?;
                        self.reject_unless(v.operand.clone(),"فشل التحقق: الشرط غير صحيح");return Ok(v);
                    }
                    "تحقق_صحيح" if args.len()==1=>{
                        let v=self.generate_expr(&args[0])?;self.requires(&v,Type::Boolean,"تحقق_صحيح")?;
                        self.reject_unless(v.operand.clone(),"فشل التحقق: الشرط غير صحيح");return Ok(v);
                    }
                    "تحقق_خطأ"|"تحقق_خطا" if args.len()==1=>{
                        let v=self.generate_expr(&args[0])?;self.requires(&v,Type::Boolean,"تحقق_خطأ")?;
                        let negated=self.new_reg();
                        self.instruction(format!("{} = xor i1 {}, true",negated,v.operand));
                        self.reject_unless(negated,"فشل التحقق: الشرط صحيح");
                        return Ok(v);
                    }
                    "اقرأ_ملف" if args.len()==1=>{
                        let path=self.generate_expr(&args[0])?;
                        self.requires(&path,Type::Text,"اقرأ_ملف")?;
                        let mode=self.module.intern_text("r");
                        let handle=self.new_reg();
                        self.instruction(format!("{} = call ptr @fopen(ptr {}, ptr @{})",handle,path.operand,mode));
                        let opened=self.new_reg();
                        self.instruction(format!("{} = icmp ne ptr {}, null",opened,handle));
                        self.reject_unless(opened,"تعذر فتح الملف للقراءة");
                        let seek_end=self.new_reg();
                        self.instruction(format!("{} = call i32 @fseek(ptr {}, i64 0, i32 2)",seek_end,handle));
                        let size=self.new_reg();
                        self.instruction(format!("{} = call i64 @ftell(ptr {})",size,handle));
                        let seek_start=self.new_reg();
                        self.instruction(format!("{} = call i32 @fseek(ptr {}, i64 0, i32 0)",seek_start,handle));
                        let room=self.new_reg();
                        self.instruction(format!("{} = add i64 {}, 1",room,size));
                        let buffer=self.new_reg();
                        self.instruction(format!("{} = call ptr @lisan_alloc(i64 {})",buffer,room));
                        let read=self.new_reg();
                        self.instruction(format!("{} = call i64 @fread(ptr {}, i64 1, i64 {}, ptr {})",read,buffer,size,handle));
                        let tail=self.new_reg();
                        self.instruction(format!("{} = getelementptr i8, ptr {}, i64 {}",tail,buffer,read));
                        self.instruction(format!("store i8 0, ptr {}",tail));
                        let closed=self.new_reg();
                        self.instruction(format!("{} = call i32 @fclose(ptr {})",closed,handle));
                        return Ok(Value{ty:Type::Text,operand:buffer});
                    }
                    "اكتب_ملف" if args.len()==2=>{
                        let path=self.generate_expr(&args[0])?;
                        self.requires(&path,Type::Text,"اكتب_ملف")?;
                        let body=self.generate_expr(&args[1])?;
                        let body=self.convert_to_text(body)?;
                        let mode=self.module.intern_text("w");
                        let handle=self.new_reg();
                        self.instruction(format!("{} = call ptr @fopen(ptr {}, ptr @{})",handle,path.operand,mode));
                        let opened=self.new_reg();
                        self.instruction(format!("{} = icmp ne ptr {}, null",opened,handle));
                        self.reject_unless(opened,"تعذر فتح الملف للكتابة");
                        let len=self.new_reg();
                        self.instruction(format!("{} = call i64 @strlen(ptr {})",len,body.operand));
                        let written=self.new_reg();
                        self.instruction(format!("{} = call i64 @fwrite(ptr {}, i64 1, i64 {}, ptr {})",written,body.operand,len,handle));
                        let closed=self.new_reg();
                        self.instruction(format!("{} = call i32 @fclose(ptr {})",closed,handle));
                        return Ok(Value{ty:Type::Boolean,operand:"true".into()});
                    }
                    "تحقق_يساوي" if args.len()==2=>{
                        let left=self.generate_expr(&args[0])?;let right=self.generate_expr(&args[1])?;
                        if left.ty!=right.ty{return Err("تحقق_يساوي تتطلب نوعين متساويين".into());}
                        let comparison=match left.ty {
                            Type::Number=>format!("fcmp oeq double {}, {}",left.operand,right.operand),
                            Type::Boolean=>format!("icmp eq i1 {}, {}",left.operand,right.operand),
                            Type::Text=>{
                                let cmp=self.new_reg();self.instruction(format!("{} = call i32 @strcmp(ptr {}, ptr {})",cmp,left.operand,right.operand));
                                format!("icmp eq i32 {}, 0",cmp)
                            },
                            Type::NumberList|Type::TextList=>{
                                let (l1,d1)=self.list_length_and_data(&left);
                                let (l2,d2)=self.list_length_and_data(&right);
                                let same_len=self.new_reg();self.instruction(format!("{} = icmp eq i64 {}, {}",same_len,l1,l2));
                                self.reject_unless(same_len,"فشل التحقق: القيمتان غير متساويتين");
                                let flag=self.new_reg();self.entry_alloca(format!("{} = alloca i1",flag));
                                self.instruction(format!("store i1 true, ptr {}",flag));
                                let i_ptr=self.new_reg();self.entry_alloca(format!("{} = alloca i64",i_ptr));
                                self.instruction(format!("store i64 0, ptr {}",i_ptr));
                                let econd=self.new_label("eq.cond");let ebody=self.new_label("eq.body");let edone=self.new_label("eq.end");
                                self.branch(&econd);self.label(&econd);
                                let e_index=self.new_reg();self.instruction(format!("{} = load i64, ptr {}",e_index,i_ptr));
                                let e_test=self.new_reg();self.instruction(format!("{} = icmp ult i64 {}, {}",e_test,e_index,l1));
                                self.instruction(format!("br i1 {}, label %{}, label %{}",e_test,ebody,edone));self.terminated=true;
                                self.label(&ebody);
                                let still=self.new_reg();self.instruction(format!("{} = load i1, ptr {}",still,flag));
                                let stop_label=self.new_label("eq.stop");let step_label=self.new_label("eq.step");
                                self.instruction(format!("br i1 {}, label %{}, label %{}",still,step_label,stop_label));self.terminated=true;
                                self.label(&step_label);
                                let match_ir=if left.ty==Type::NumberList {
                                    let pa=self.new_reg();self.instruction(format!("{} = getelementptr double, ptr {}, i64 {}",pa,d1,e_index));
                                    let va=self.new_reg();self.instruction(format!("{} = load double, ptr {}",va,pa));
                                    let pb=self.new_reg();self.instruction(format!("{} = getelementptr double, ptr {}, i64 {}",pb,d2,e_index));
                                    let vb=self.new_reg();self.instruction(format!("{} = load double, ptr {}",vb,pb));
                                    let same=self.new_reg();self.instruction(format!("{} = fcmp oeq double {}, {}",same,va,vb));
                                    same
                                } else {
                                    let pa=self.new_reg();self.instruction(format!("{} = getelementptr ptr, ptr {}, i64 {}",pa,d1,e_index));
                                    let va=self.new_reg();self.instruction(format!("{} = load ptr, ptr {}",va,pa));
                                    let pb=self.new_reg();self.instruction(format!("{} = getelementptr ptr, ptr {}, i64 {}",pb,d2,e_index));
                                    let vb=self.new_reg();self.instruction(format!("{} = load ptr, ptr {}",vb,pb));
                                    let cmp=self.new_reg();self.instruction(format!("{} = call i32 @strcmp(ptr {}, ptr {})",cmp,va,vb));
                                    let same=self.new_reg();self.instruction(format!("{} = icmp eq i32 {}, 0",same,cmp));
                                    same
                                };
                                self.instruction(format!("store i1 {}, ptr {}",match_ir,flag));
                                let e_next=self.new_reg();self.instruction(format!("{} = add i64 {}, 1",e_next,e_index));
                                self.instruction(format!("store i64 {}, ptr {}",e_next,i_ptr));
                                self.branch(&econd);
                                self.label(&stop_label);
                                self.branch(&edone);
                                self.label(&edone);
                                let final_flag=self.new_reg();self.instruction(format!("{} = load i1, ptr {}",final_flag,flag));
                                format!("icmp eq i1 {}, true",final_flag)
                            },
                            Type::Instance(_)=>return Err("تحقق_يساوي للأصناف غير مدعوم بعد".into()),
                            Type::Map|Type::Dynamic=>return Err("تحقق_يساوي للقواميس والقيم غير مدعوم بعد".into()),
                        };
                        let eq=self.new_reg();self.instruction(format!("{} = {}",eq,comparison));
                        self.reject_unless(eq.clone(),"فشل التحقق: القيمتان غير متساويتين");
                        return Ok(Value{ty:Type::Boolean,operand:eq});
                    }
                    "عدد" if args.len()==1=>{
                        let v=self.generate_expr(&args[0])?;
                        if v.ty==Type::Number {return Ok(v);}
                        self.requires(&v,Type::Text,"عدد")?;
                        let reg=self.new_reg();self.instruction(format!("{} = call double @strtod(ptr {}, ptr null)",reg,v.operand));
                        return Ok(Value{ty:Type::Number,operand:reg});
                    }
                    "يحتوي" if args.len()==2=>{
                        let hay=self.generate_expr(&args[0])?;
                        let needle=self.generate_expr(&args[1])?;
                        if hay.ty==Type::Text {
                            self.requires(&needle,Type::Text,"يحتوي")?;
                            let hit=self.new_reg();self.instruction(format!("{} = call ptr @strstr(ptr {}, ptr {})",hit,hay.operand,needle.operand));
                            let found=self.new_reg();self.instruction(format!("{} = icmp ne ptr {}, null",found,hit));
                            return Ok(Value{ty:Type::Boolean,operand:found});
                        }
                        let (length,data)=self.list_length_and_data(&hay);
                        let flag=self.new_reg();self.entry_alloca(format!("{} = alloca i1",flag));
                        self.instruction(format!("store i1 false, ptr {}",flag));
                        let i_ptr=self.new_reg();self.entry_alloca(format!("{} = alloca i64",i_ptr));
                        self.instruction(format!("store i64 0, ptr {}",i_ptr));
                        let ccond=self.new_label("has.cond");let cbody=self.new_label("has.body");let cend=self.new_label("has.end");
                        self.branch(&ccond);self.label(&ccond);
                        let c_index=self.new_reg();self.instruction(format!("{} = load i64, ptr {}",c_index,i_ptr));
                        let c_test=self.new_reg();self.instruction(format!("{} = icmp ult i64 {}, {}",c_test,c_index,length));
                        self.instruction(format!("br i1 {}, label %{}, label %{}",c_test,cbody,cend));self.terminated=true;
                        self.label(&cbody);
                        let same=if hay.ty==Type::NumberList {
                            self.requires(&needle,Type::Number,"يحتوي")?;
                            let slot=self.new_reg();self.instruction(format!("{} = getelementptr double, ptr {}, i64 {}",slot,data,c_index));
                            let val=self.new_reg();self.instruction(format!("{} = load double, ptr {}",val,slot));
                            let eq=self.new_reg();self.instruction(format!("{} = fcmp oeq double {}, {}",eq,val,needle.operand));
                            eq
                        } else {
                            self.requires(&needle,Type::Text,"يحتوي")?;
                            let slot=self.new_reg();self.instruction(format!("{} = getelementptr ptr, ptr {}, i64 {}",slot,data,c_index));
                            let val=self.new_reg();self.instruction(format!("{} = load ptr, ptr {}",val,slot));
                            let cmp=self.new_reg();self.instruction(format!("{} = call i32 @strcmp(ptr {}, ptr {})",cmp,val,needle.operand));
                            let eq=self.new_reg();self.instruction(format!("{} = icmp eq i32 {}, 0",eq,cmp));
                            eq
                        };
                        self.instruction(format!("store i1 {}, ptr {}",same,flag));
                        let c_next=self.new_reg();self.instruction(format!("{} = add i64 {}, 1",c_next,c_index));
                        self.instruction(format!("store i64 {}, ptr {}",c_next,i_ptr));
                        self.branch(&ccond);self.label(&cend);
                        let out=self.new_reg();self.instruction(format!("{} = load i1, ptr {}",out,flag));
                        return Ok(Value{ty:Type::Boolean,operand:out});
                    }
                    "عدد_صحيح" if args.len()==1=>{
                        let v=self.generate_expr(&args[0])?;
                        let num=if v.ty==Type::Number {v} else {
                            self.requires(&v,Type::Text,"عدد_صحيح")?;
                            let parsed=self.new_reg();self.instruction(format!("{} = call double @strtod(ptr {}, ptr null)",parsed,v.operand));
                            Value{ty:Type::Number,operand:parsed}
                        };
                        let reg=self.new_reg();self.instruction(format!("{} = call double @llvm.trunc.f64(double {})",reg,num.operand));
                        self.module.intrinsics.insert("trunc".into());
                        return Ok(Value{ty:Type::Number,operand:reg});
                    }
                    "اقتطع" if args.len()==3=>{
                        let text=self.generate_expr(&args[0])?;self.requires(&text,Type::Text,"اقتطع")?;
                        let first=self.generate_expr(&args[1])?;self.requires(&first,Type::Number,"اقتطع")?;
                        let last=self.generate_expr(&args[2])?;self.requires(&last,Type::Number,"اقتطع")?;
                        let first_floor=self.new_reg();self.instruction(format!("{} = call double @llvm.floor.f64(double {})",first_floor,first.operand));
                        self.module.intrinsics.insert("floor".into());
                        let first_ok=self.new_reg();self.instruction(format!("{} = fcmp oeq double {}, {}",first_ok,first.operand,first_floor));
                        let last_floor=self.new_reg();self.instruction(format!("{} = call double @llvm.floor.f64(double {})",last_floor,last.operand));
                        let last_ok=self.new_reg();self.instruction(format!("{} = fcmp oeq double {}, {}",last_ok,last.operand,last_floor));
                        let ints=self.new_reg();self.instruction(format!("{} = and i1 {}, {}",ints,first_ok,last_ok));
                        self.reject_unless(ints,"خطأ: حدود اقتطع يجب أن تكون أعدادًا صحيحة");
                        let non_negative=self.new_reg();self.instruction(format!("{} = fcmp oge double {}, 0.0",non_negative,first.operand));
                        self.reject_unless(non_negative,"خطأ: حدود اقتطع يجب ألا تكون سالبة");
                        let ordered=self.new_reg();self.instruction(format!("{} = fcmp ole double {}, {}",ordered,first.operand,last.operand));
                        self.reject_unless(ordered,"خطأ: بداية اقتطع يجب ألا تتجاوز نهايتها");
                        let chars=self.new_reg();self.instruction(format!("{} = call i64 @lisan_utf8_len(ptr {})",chars,text.operand));
                        let chars_float=self.new_reg();self.instruction(format!("{} = uitofp i64 {} to double",chars_float,chars));
                        let within=self.new_reg();self.instruction(format!("{} = fcmp ole double {}, {}",within,last.operand,chars_float));
                        self.reject_unless(within,"خطأ: حدود الاقتطاع غير صحيحة");
                        let first_index=self.new_reg();self.instruction(format!("{} = fptoui double {} to i64",first_index,first.operand));
                        let last_index=self.new_reg();self.instruction(format!("{} = fptoui double {} to i64",last_index,last.operand));
                        let start_off=self.new_reg();self.instruction(format!("{} = call i64 @lisan_utf8_offset(ptr {}, i64 {})",start_off,text.operand,first_index));
                        let end_off=self.new_reg();self.instruction(format!("{} = call i64 @lisan_utf8_offset(ptr {}, i64 {})",end_off,text.operand,last_index));
                        let span=self.new_reg();self.instruction(format!("{} = sub i64 {}, {}",span,end_off,start_off));
                        let room=self.new_reg();self.instruction(format!("{} = add i64 {}, 1",room,span));
                        let buffer=self.new_reg();self.instruction(format!("{} = call ptr @lisan_alloc(i64 {})",buffer,room));
                        let src=self.new_reg();self.instruction(format!("{} = getelementptr i8, ptr {}, i64 {}",src,text.operand,start_off));
                        self.instruction(format!("call ptr @memcpy(ptr {}, ptr {}, i64 {})",buffer,src,span));
                        let zero=self.new_reg();self.instruction(format!("{} = getelementptr i8, ptr {}, i64 {}",zero,buffer,span));
                        self.instruction(format!("store i8 0, ptr {}",zero));
                        return Ok(Value{ty:Type::Text,operand:buffer});
                    }
                    "وضع_المنفذ" if args.len()==2=>{
                        let _pin=self.generate_expr(&args[0])?;
                        let _mode=self.generate_expr(&args[1])?;
                        return Ok(Value{ty:Type::Boolean,operand:"true".into()});
                    }
                    "اكتب_رقمي" if args.len()==2=>{
                        let _pin=self.generate_expr(&args[0])?;
                        let v=self.generate_expr(&args[1])?;
                        match v.ty {
                            Type::Number=>return Ok(v),
                            Type::Boolean=>{let n=self.new_reg();self.instruction(format!("{} = uitofp i1 {} to double",n,v.operand));return Ok(Value{ty:Type::Number,operand:n});}
                            _=>return Ok(Value{ty:Type::Number,operand:"1.0".into()}),
                        }
                    }
                    "اقرأ_رقمي" if args.len()==1=>{
                        let _pin=self.generate_expr(&args[0])?;
                        return Ok(Value{ty:Type::Number,operand:"0.0".into()});
                    }
                    "اكتب_تماثلي" if args.len()==2=>{
                        let _pin=self.generate_expr(&args[0])?;
                        let v=self.generate_expr(&args[1])?;
                        self.requires(&v,Type::Number,"قيمة اكتب_تماثلي")?;
                        let lo=self.new_reg();self.instruction(format!("{} = fcmp olt double {}, 0.0",lo,v.operand));
                        let a=self.new_reg();self.instruction(format!("{} = select i1 {}, double 0.0, double {}",a,lo,v.operand));
                        let hi=self.new_reg();self.instruction(format!("{} = fcmp ogt double {}, 255.0",hi,a));
                        let b=self.new_reg();self.instruction(format!("{} = select i1 {}, double 255.0, double {}",b,hi,a));
                        return Ok(Value{ty:Type::Number,operand:b});
                    }
                    "اقرأ_تماثلي" if args.len()==1=>{
                        let _pin=self.generate_expr(&args[0])?;
                        return Ok(Value{ty:Type::Number,operand:"512.0".into()});
                    }
                    "تسلسلي_اطبع" if args.len()==1=>{
                        let v=self.generate_expr(&args[0])?;
                        match v.ty {
                            Type::Text=>self.instruction(format!("call i32 @puts(ptr {})",v.operand)),
                            Type::Number=>{let t=self.new_reg();self.instruction(format!("{} = call ptr @lisan_num_text(double {})",t,v.operand));self.instruction(format!("call i32 @puts(ptr {})",t));}
                            Type::Dynamic=>{let t=self.new_reg();self.instruction(format!("{} = call ptr @lisan_value_as_text(ptr {})",t,v.operand));self.instruction(format!("call i32 @puts(ptr {})",t));}
                            _=>return Err("تسلسلي_اطبع تدعم النصوص والأعداد في المترجم الأصلي".into()),
                        }
                        return Ok(Value{ty:Type::Number,operand:"0.0".into()});
                    }
                    "يبدأ_ب"|"يبدا_ب" if args.len()==2=>{
                        let text=self.generate_expr(&args[0])?;
                        let prefix=self.generate_expr(&args[1])?;
                        self.requires(&text,Type::Text,"يبدأ_ب")?;
                        self.requires(&prefix,Type::Text,"يبدأ_ب")?;
                        let n=self.new_reg();self.instruction(format!("{} = call i64 @strlen(ptr {})",n,prefix.operand));
                        let cmp=self.new_reg();self.instruction(format!("{} = call i32 @strncmp(ptr {}, ptr {}, i64 {})",cmp,text.operand,prefix.operand,n));
                        let z=self.new_reg();self.instruction(format!("{} = icmp eq i32 {}, 0",z,cmp));
                        return Ok(Value{ty:Type::Boolean,operand:z});
                    }
                    "ينتهي_ب"|"ينتهي_بـ" if args.len()==2=>{
                        let text=self.generate_expr(&args[0])?;
                        let suffix=self.generate_expr(&args[1])?;
                        self.requires(&text,Type::Text,"ينتهي_ب")?;
                        self.requires(&suffix,Type::Text,"ينتهي_ب")?;
                        let ln=self.new_reg();self.instruction(format!("{} = call i64 @strlen(ptr {})",ln,text.operand));
                        let sn=self.new_reg();self.instruction(format!("{} = call i64 @strlen(ptr {})",sn,suffix.operand));
                        let fits=self.new_reg();self.instruction(format!("{} = icmp uge i64 {}, {}",fits,ln,sn));
                        let ok_l=self.new_label("ends.ok");let no_l=self.new_label("ends.no");let end_l=self.new_label("ends.end");
                        let res=self.new_reg();self.entry_alloca(format!("{} = alloca i1",res));
                        self.instruction(format!("store i1 false, ptr {}",res));
                        self.instruction(format!("br i1 {}, label %{}, label %{}",fits,ok_l,end_l));self.terminated=true;
                        self.label(&ok_l);
                        let off=self.new_reg();self.instruction(format!("{} = sub i64 {}, {}",off,ln,sn));
                        let tail=self.new_reg();self.instruction(format!("{} = getelementptr i8, ptr {}, i64 {}",tail,text.operand,off));
                        let cmp=self.new_reg();self.instruction(format!("{} = call i32 @strcmp(ptr {}, ptr {})",cmp,tail,suffix.operand));
                        let z=self.new_reg();self.instruction(format!("{} = icmp eq i32 {}, 0",z,cmp));
                        self.instruction(format!("store i1 {}, ptr {}",z,res));
                        self.branch(&end_l);
                        self.label(&end_l);
                        let out=self.new_reg();self.instruction(format!("{} = load i1, ptr {}",out,res));
                        return Ok(Value{ty:Type::Boolean,operand:out});
                    }
                    "ابحث" if args.len()==2=>{
                        let v=self.generate_expr(&args[0])?;
                        if v.ty!=Type::NumberList && v.ty!=Type::TextList {return Err("ابحث تتطلب قائمة".into());}
                        let needle=self.generate_expr(&args[1])?;
                        let is_num=v.ty==Type::NumberList;
                        if is_num {self.requires(&needle,Type::Number,"ابحث")?;} else {self.requires(&needle,Type::Text,"ابحث")?;}
                        let elem=if is_num {"double"} else {"ptr"};
                        let (len,data)=self.list_length_and_data(&v);
                        let res=self.new_reg();self.entry_alloca(format!("{} = alloca double",res));
                        self.instruction(format!("store double -1.0, ptr {}",res));
                        let idx=self.new_reg();self.entry_alloca(format!("{} = alloca i64",idx));
                        self.instruction(format!("store i64 0, ptr {}",idx));
                        let cond=self.new_label("find.cond");let body=self.new_label("find.body");let hit=self.new_label("find.hit");let step=self.new_label("find.step");let done=self.new_label("find.end");
                        self.branch(&cond);self.label(&cond);
                        let i=self.new_reg();self.instruction(format!("{} = load i64, ptr {}",i,idx));
                        let more=self.new_reg();self.instruction(format!("{} = icmp ult i64 {}, {}",more,i,len));
                        self.instruction(format!("br i1 {}, label %{}, label %{}",more,body,done));self.terminated=true;
                        self.label(&body);
                        let slot=self.new_reg();self.instruction(format!("{} = getelementptr {}, ptr {}, i64 {}",slot,elem,data,i));
                        let item=self.new_reg();self.instruction(format!("{} = load {}, ptr {}",item,elem,slot));
                        let same=if is_num {
                            let c=self.new_reg();self.instruction(format!("{} = fcmp oeq double {}, {}",c,item,needle.operand));c
                        } else {
                            let c=self.new_reg();self.instruction(format!("{} = call i32 @strcmp(ptr {}, ptr {})",c,item,needle.operand));
                            let z=self.new_reg();self.instruction(format!("{} = icmp eq i32 {}, 0",z,c));z
                        };
                        self.instruction(format!("br i1 {}, label %{}, label %{}",same,hit,step));self.terminated=true;
                        self.label(&hit);
                        let d=self.new_reg();self.instruction(format!("{} = uitofp i64 {} to double",d,i));
                        self.instruction(format!("store double {}, ptr {}",d,res));
                        self.branch(&done);
                        self.label(&step);
                        let nxt=self.new_reg();self.instruction(format!("{} = add i64 {}, 1",nxt,i));
                        self.instruction(format!("store i64 {}, ptr {}",nxt,idx));
                        self.branch(&cond);
                        self.label(&done);
                        let out=self.new_reg();self.instruction(format!("{} = load double, ptr {}",out,res));
                        return Ok(Value{ty:Type::Number,operand:out});
                    }
                    "عكس" if args.len()==1=>{
                        let v=self.generate_expr(&args[0])?;
                        if v.ty==Type::Text {
                            let chars=self.new_reg();self.instruction(format!("{} = call i64 @lisan_utf8_len(ptr {})",chars,v.operand));
                            let room=self.new_reg();self.instruction(format!("{} = mul i64 {}, 4",room,chars));
                            let size=self.new_reg();self.instruction(format!("{} = add i64 {}, 1",size,room));
                            let buf=self.new_reg();self.instruction(format!("{} = call ptr @lisan_alloc(i64 {})",buf,size));
                            self.instruction(format!("store i8 0, ptr {}",buf));
                            let idx=self.new_reg();self.entry_alloca(format!("{} = alloca i64",idx));
                            self.instruction(format!("store i64 0, ptr {}",idx));
                            let cond=self.new_label("trev.cond");let body=self.new_label("trev.body");let done=self.new_label("trev.end");
                            self.branch(&cond);self.label(&cond);
                            let i=self.new_reg();self.instruction(format!("{} = load i64, ptr {}",i,idx));
                            let more=self.new_reg();self.instruction(format!("{} = icmp ult i64 {}, {}",more,i,chars));
                            self.instruction(format!("br i1 {}, label %{}, label %{}",more,body,done));self.terminated=true;
                            self.label(&body);
                            let back=self.new_reg();self.instruction(format!("{} = sub i64 {}, 1",back,chars));
                            let pos=self.new_reg();self.instruction(format!("{} = sub i64 {}, {}",pos,back,i));
                            let ch=self.new_reg();self.instruction(format!("{} = call ptr @lisan_utf8_char(ptr {}, i64 {})",ch,v.operand,pos));
                            let glued=self.new_reg();self.instruction(format!("{} = call ptr @strcat(ptr {}, ptr {})",glued,buf,ch));
                            let nxt=self.new_reg();self.instruction(format!("{} = add i64 {}, 1",nxt,i));
                            self.instruction(format!("store i64 {}, ptr {}",nxt,idx));
                            self.branch(&cond);
                            self.label(&done);
                            return Ok(Value{ty:Type::Text,operand:buf});
                        }
                        if v.ty!=Type::NumberList && v.ty!=Type::TextList {return Err("عكس تتطلب قائمة أو نصًا".into());}
                        let elem=if v.ty==Type::NumberList {"double"} else {"ptr"};
                        let (len,data)=self.list_length_and_data(&v);
                        let bytes=self.new_reg();self.instruction(format!("{} = mul i64 {}, 8",bytes,len));
                        let buf=self.new_reg();self.instruction(format!("{} = call ptr @lisan_alloc(i64 {})",buf,bytes));
                        let idx=self.new_reg();self.entry_alloca(format!("{} = alloca i64",idx));
                        self.instruction(format!("store i64 0, ptr {}",idx));
                        let cond=self.new_label("rev.cond");let body=self.new_label("rev.body");let done=self.new_label("rev.end");
                        self.branch(&cond);self.label(&cond);
                        let i=self.new_reg();self.instruction(format!("{} = load i64, ptr {}",i,idx));
                        let more=self.new_reg();self.instruction(format!("{} = icmp ult i64 {}, {}",more,i,len));
                        self.instruction(format!("br i1 {}, label %{}, label %{}",more,body,done));self.terminated=true;
                        self.label(&body);
                        let src=self.new_reg();self.instruction(format!("{} = getelementptr {}, ptr {}, i64 {}",src,elem,data,i));
                        let val=self.new_reg();self.instruction(format!("{} = load {}, ptr {}",val,elem,src));
                        let back=self.new_reg();self.instruction(format!("{} = sub i64 {}, 1",back,len));
                        let pos=self.new_reg();self.instruction(format!("{} = sub i64 {}, {}",pos,back,i));
                        let dst=self.new_reg();self.instruction(format!("{} = getelementptr {}, ptr {}, i64 {}",dst,elem,buf,pos));
                        self.instruction(format!("store {} {}, ptr {}",elem,val,dst));
                        let nxt=self.new_reg();self.instruction(format!("{} = add i64 {}, 1",nxt,i));
                        self.instruction(format!("store i64 {}, ptr {}",nxt,idx));
                        self.branch(&cond);
                        self.label(&done);
                        let first=self.new_reg();self.instruction(format!("{} = insertvalue {{ i64, ptr }} poison, i64 {}, 0",first,len));
                        let second=self.new_reg();self.instruction(format!("{} = insertvalue {{ i64, ptr }} {}, ptr {}, 1",second,first,buf));
                        return Ok(Value{ty:v.ty,operand:second});
                    }
                    "فرز" if args.len()==1=>{
                        let v=self.generate_expr(&args[0])?;
                        self.requires(&v,Type::NumberList,"فرز")?;
                        let (len,data)=self.list_length_and_data(&v);
                        let sorted=self.new_reg();self.instruction(format!("{} = call ptr @lisan_sorted_copy(ptr {}, i64 {})",sorted,data,len));
                        let first=self.new_reg();self.instruction(format!("{} = insertvalue {{ i64, ptr }} poison, i64 {}, 0",first,len));
                        let second=self.new_reg();self.instruction(format!("{} = insertvalue {{ i64, ptr }} {}, ptr {}, 1",second,first,sorted));
                        return Ok(Value{ty:Type::NumberList,operand:second});
                    }
                    "وسيط" if args.len()==1=>{
                        let v=self.generate_expr(&args[0])?;
                        self.requires(&v,Type::NumberList,"وسيط")?;
                        let (len,data)=self.list_length_and_data(&v);
                        let sorted=self.new_reg();self.instruction(format!("{} = call ptr @lisan_sorted_copy(ptr {}, i64 {})",sorted,data,len));
                        let res=self.new_reg();self.entry_alloca(format!("{} = alloca double",res));
                        self.instruction(format!("store double 0.0, ptr {}",res));
                        let empty=self.new_reg();self.instruction(format!("{} = icmp eq i64 {}, 0",empty,len));
                        let body=self.new_label("med.body");let odd_l=self.new_label("med.odd");let even_l=self.new_label("med.even");let end_l=self.new_label("med.end");
                        self.instruction(format!("br i1 {}, label %{}, label %{}",empty,end_l,body));self.terminated=true;
                        self.label(&body);
                        let half=self.new_reg();self.instruction(format!("{} = udiv i64 {}, 2",half,len));
                        let rem=self.new_reg();self.instruction(format!("{} = and i64 {}, 1",rem,len));
                        let isodd=self.new_reg();self.instruction(format!("{} = icmp ne i64 {}, 0",isodd,rem));
                        self.instruction(format!("br i1 {}, label %{}, label %{}",isodd,odd_l,even_l));self.terminated=true;
                        self.label(&odd_l);
                        let p1=self.new_reg();self.instruction(format!("{} = getelementptr double, ptr {}, i64 {}",p1,sorted,half));
                        let v1=self.new_reg();self.instruction(format!("{} = load double, ptr {}",v1,p1));
                        self.instruction(format!("store double {}, ptr {}",v1,res));
                        self.branch(&end_l);
                        self.label(&even_l);
                        let hm1=self.new_reg();self.instruction(format!("{} = sub i64 {}, 1",hm1,half));
                        let pa=self.new_reg();self.instruction(format!("{} = getelementptr double, ptr {}, i64 {}",pa,sorted,hm1));
                        let va=self.new_reg();self.instruction(format!("{} = load double, ptr {}",va,pa));
                        let pb=self.new_reg();self.instruction(format!("{} = getelementptr double, ptr {}, i64 {}",pb,sorted,half));
                        let vb=self.new_reg();self.instruction(format!("{} = load double, ptr {}",vb,pb));
                        let sum=self.new_reg();self.instruction(format!("{} = fadd double {}, {}",sum,va,vb));
                        let avg=self.new_reg();self.instruction(format!("{} = fdiv double {}, 2.0",avg,sum));
                        self.instruction(format!("store double {}, ptr {}",avg,res));
                        self.branch(&end_l);
                        self.label(&end_l);
                        let out=self.new_reg();self.instruction(format!("{} = load double, ptr {}",out,res));
                        return Ok(Value{ty:Type::Number,operand:out});
                    }
                    "منوال" if args.len()==1=>{
                        let v=self.generate_expr(&args[0])?;
                        self.requires(&v,Type::NumberList,"منوال")?;
                        let (len,data)=self.list_length_and_data(&v);
                        let sorted=self.new_reg();self.instruction(format!("{} = call ptr @lisan_sorted_copy(ptr {}, i64 {})",sorted,data,len));
                        let res=self.new_reg();self.entry_alloca(format!("{} = alloca double",res));
                        let best=self.new_reg();self.entry_alloca(format!("{} = alloca double",best));
                        let bestc=self.new_reg();self.entry_alloca(format!("{} = alloca i64",bestc));
                        let cur=self.new_reg();self.entry_alloca(format!("{} = alloca double",cur));
                        let curc=self.new_reg();self.entry_alloca(format!("{} = alloca i64",curc));
                        let idx=self.new_reg();self.entry_alloca(format!("{} = alloca i64",idx));
                        let empty=self.new_reg();self.instruction(format!("{} = icmp eq i64 {}, 0",empty,len));
                        let empty_l=self.new_label("mode.empty");let body=self.new_label("mode.body");let next_l=self.new_label("mode.next");
                        let step_l=self.new_label("mode.step");let incr_l=self.new_label("mode.incr");let reset_l=self.new_label("mode.reset");
                        let take_l=self.new_label("mode.take");let keep_l=self.new_label("mode.keep");let done_l=self.new_label("mode.done");let fin=self.new_label("mode.fin");
                        self.instruction(format!("br i1 {}, label %{}, label %{}",empty,empty_l,body));self.terminated=true;
                        self.label(&empty_l);
                        self.instruction(format!("store double 0.0, ptr {}",res));
                        self.branch(&fin);
                        self.label(&body);
                        let f0=self.new_reg();self.instruction(format!("{} = load double, ptr {}",f0,sorted));
                        self.instruction(format!("store double {}, ptr {}",f0,cur));
                        self.instruction(format!("store i64 1, ptr {}",curc));
                        self.instruction(format!("store double {}, ptr {}",f0,best));
                        self.instruction(format!("store i64 1, ptr {}",bestc));
                        self.instruction(format!("store i64 1, ptr {}",idx));
                        self.branch(&next_l);
                        self.label(&next_l);
                        let i=self.new_reg();self.instruction(format!("{} = load i64, ptr {}",i,idx));
                        let over=self.new_reg();self.instruction(format!("{} = icmp uge i64 {}, {}",over,i,len));
                        self.instruction(format!("br i1 {}, label %{}, label %{}",over,done_l,step_l));self.terminated=true;
                        self.label(&step_l);
                        let p=self.new_reg();self.instruction(format!("{} = getelementptr double, ptr {}, i64 {}",p,sorted,i));
                        let val=self.new_reg();self.instruction(format!("{} = load double, ptr {}",val,p));
                        let cv=self.new_reg();self.instruction(format!("{} = load double, ptr {}",cv,cur));
                        let same=self.new_reg();self.instruction(format!("{} = fcmp oeq double {}, {}",same,val,cv));
                        self.instruction(format!("br i1 {}, label %{}, label %{}",same,incr_l,reset_l));self.terminated=true;
                        self.label(&incr_l);
                        let cc=self.new_reg();self.instruction(format!("{} = load i64, ptr {}",cc,curc));
                        let cc1=self.new_reg();self.instruction(format!("{} = add i64 {}, 1",cc1,cc));
                        self.instruction(format!("store i64 {}, ptr {}",cc1,curc));
                        let i1=self.new_reg();self.instruction(format!("{} = add i64 {}, 1",i1,i));
                        self.instruction(format!("store i64 {}, ptr {}",i1,idx));
                        self.branch(&next_l);
                        self.label(&reset_l);
                        let cc2=self.new_reg();self.instruction(format!("{} = load i64, ptr {}",cc2,curc));
                        let bc=self.new_reg();self.instruction(format!("{} = load i64, ptr {}",bc,bestc));
                        let better=self.new_reg();self.instruction(format!("{} = icmp ugt i64 {}, {}",better,cc2,bc));
                        self.instruction(format!("br i1 {}, label %{}, label %{}",better,take_l,keep_l));self.terminated=true;
                        self.label(&take_l);
                        let cv2=self.new_reg();self.instruction(format!("{} = load double, ptr {}",cv2,cur));
                        self.instruction(format!("store double {}, ptr {}",cv2,best));
                        self.instruction(format!("store i64 {}, ptr {}",cc2,bestc));
                        self.branch(&keep_l);
                        self.label(&keep_l);
                        self.instruction(format!("store double {}, ptr {}",val,cur));
                        self.instruction(format!("store i64 1, ptr {}",curc));
                        let i2=self.new_reg();self.instruction(format!("{} = add i64 {}, 1",i2,i));
                        self.instruction(format!("store i64 {}, ptr {}",i2,idx));
                        self.branch(&next_l);
                        self.label(&done_l);
                        let cc3=self.new_reg();self.instruction(format!("{} = load i64, ptr {}",cc3,curc));
                        let bc3=self.new_reg();self.instruction(format!("{} = load i64, ptr {}",bc3,bestc));
                        let lastbetter=self.new_reg();self.instruction(format!("{} = icmp ugt i64 {}, {}",lastbetter,cc3,bc3));
                        let last_l=self.new_label("mode.last");let store_l=self.new_label("mode.store");
                        self.instruction(format!("br i1 {}, label %{}, label %{}",lastbetter,last_l,store_l));self.terminated=true;
                        self.label(&last_l);
                        let cv3=self.new_reg();self.instruction(format!("{} = load double, ptr {}",cv3,cur));
                        self.instruction(format!("store double {}, ptr {}",cv3,best));
                        self.branch(&store_l);
                        self.label(&store_l);
                        let bv=self.new_reg();self.instruction(format!("{} = load double, ptr {}",bv,best));
                        self.instruction(format!("store double {}, ptr {}",bv,res));
                        self.branch(&fin);
                        self.label(&fin);
                        let out=self.new_reg();self.instruction(format!("{} = load double, ptr {}",out,res));
                        return Ok(Value{ty:Type::Number,operand:out});
                    }
                    "ترميز_json" if args.len()==1=>{
                        let v=self.generate_expr(&args[0])?;
                        return self.json_text(&v);
                    }
                    "مضروب" if args.len()==1=>{
                        let n=self.generate_expr(&args[0])?;self.requires(&n,Type::Number,"مضروب")?;
                        let whole=self.new_reg();self.instruction(format!("{} = call double @llvm.floor.f64(double {})",whole,n.operand));
                        self.module.intrinsics.insert("floor".into());
                        let integral=self.new_reg();self.instruction(format!("{} = fcmp oeq double {}, {}",integral,n.operand,whole));
                        let positive=self.new_reg();self.instruction(format!("{} = fcmp oge double {}, 0.0",positive,n.operand));
                        let ok=self.new_reg();self.instruction(format!("{} = and i1 {}, {}",ok,integral,positive));
                        self.reject_unless(ok,"خطأ: مضروب تتطلب عددًا صحيحًا غير سالب");
                        let acc=self.new_reg();self.entry_alloca(format!("{} = alloca double",acc));
                        self.instruction(format!("store double 1.0, ptr {}",acc));
                        let i=self.new_reg();self.entry_alloca(format!("{} = alloca double",i));
                        self.instruction(format!("store double 2.0, ptr {}",i));
                        let cond=self.new_label("fact.cond");let body=self.new_label("fact.body");let done=self.new_label("fact.end");
                        self.branch(&cond);self.label(&cond);
                        let cur=self.new_reg();self.instruction(format!("{} = load double, ptr {}",cur,i));
                        let test=self.new_reg();self.instruction(format!("{} = fcmp ole double {}, {}",test,cur,n.operand));
                        self.instruction(format!("br i1 {}, label %{}, label %{}",test,body,done));self.terminated=true;
                        self.label(&body);
                        let accv=self.new_reg();self.instruction(format!("{} = load double, ptr {}",accv,acc));
                        let prod=self.new_reg();self.instruction(format!("{} = fmul double {}, {}",prod,accv,cur));
                        self.instruction(format!("store double {}, ptr {}",prod,acc));
                        let nxt=self.new_reg();self.instruction(format!("{} = fadd double {}, 1.0",nxt,cur));
                        self.instruction(format!("store double {}, ptr {}",nxt,i));
                        self.branch(&cond);
                        self.label(&done);
                        let out=self.new_reg();self.instruction(format!("{} = load double, ptr {}",out,acc));
                        return Ok(Value{ty:Type::Number,operand:out});
                    }
                    "وقت_دقيق_ملي"|"time_ms" if args.is_empty()=>{
                        let tv=self.new_reg();self.entry_alloca(format!("{} = alloca {{ i64, i64 }}",tv));
                        let rc=self.new_reg();self.instruction(format!("{} = call i32 @gettimeofday(ptr {}, ptr null)",rc,tv));
                        let secp=self.new_reg();self.instruction(format!("{} = getelementptr {{ i64, i64 }}, ptr {}, i32 0, i32 0",secp,tv));
                        let sec=self.new_reg();self.instruction(format!("{} = load i64, ptr {}",sec,secp));
                        let usecp=self.new_reg();self.instruction(format!("{} = getelementptr {{ i64, i64 }}, ptr {}, i32 0, i32 1",usecp,tv));
                        let usec=self.new_reg();self.instruction(format!("{} = load i64, ptr {}",usec,usecp));
                        let sec_f=self.new_reg();self.instruction(format!("{} = uitofp i64 {} to double",sec_f,sec));
                        let usec_f=self.new_reg();self.instruction(format!("{} = uitofp i64 {} to double",usec_f,usec));
                        let ms_sec=self.new_reg();self.instruction(format!("{} = fmul double {}, 1000.0",ms_sec,sec_f));
                        let ms_usec=self.new_reg();self.instruction(format!("{} = fdiv double {}, 1000.0",ms_usec,usec_f));
                        let total=self.new_reg();self.instruction(format!("{} = fadd double {}, {}",total,ms_sec,ms_usec));
                        return Ok(Value{ty:Type::Number,operand:total});
                    }
                    "كرر" if args.len()==2=>{
                        let text=self.generate_expr(&args[0])?;self.requires(&text,Type::Text,"كرر")?;
                        let count=self.generate_expr(&args[1])?;self.requires(&count,Type::Number,"كرر")?;
                        let finite=self.new_reg();self.instruction(format!("{} = fcmp ord double {}, {}",finite,count.operand,count.operand));
                        let whole=self.new_reg();self.instruction(format!("{} = call double @llvm.floor.f64(double {})",whole,count.operand));
                        self.module.intrinsics.insert("floor".into());
                        let integral=self.new_reg();self.instruction(format!("{} = fcmp oeq double {}, {}",integral,count.operand,whole));
                        let positive=self.new_reg();self.instruction(format!("{} = fcmp oge double {}, 0.0",positive,count.operand));
                        let ok_a=self.new_reg();self.instruction(format!("{} = and i1 {}, {}",ok_a,finite,integral));
                        let ok=self.new_reg();self.instruction(format!("{} = and i1 {}, {}",ok,ok_a,positive));
                        self.reject_unless(ok,"خطأ: عدد التكرار في كرر يجب أن يكون عددًا صحيحًا غير سالب");
                        let times=self.new_reg();self.instruction(format!("{} = fptoui double {} to i64",times,count.operand));
                        let unit=self.new_reg();self.instruction(format!("{} = call i64 @strlen(ptr {})",unit,text.operand));
                        let total=self.new_reg();self.instruction(format!("{} = mul i64 {}, {}",total,unit,times));
                        let within=self.new_reg();self.instruction(format!("{} = icmp ule i64 {}, 2000000",within,total));
                        self.reject_unless(within,"خطأ: النص المكرر تجاوز الحد الأقصى (2 ميغابايت)");
                        let room=self.new_reg();self.instruction(format!("{} = add i64 {}, 1",room,total));
                        let buffer=self.new_reg();self.instruction(format!("{} = call ptr @lisan_alloc(i64 {})",buffer,room));
                        let i_ptr=self.new_reg();self.entry_alloca(format!("{} = alloca i64",i_ptr));
                        self.instruction(format!("store i64 0, ptr {}",i_ptr));
                        let rcond=self.new_label("rep.cond");let rbody=self.new_label("rep.body");let rend=self.new_label("rep.end");
                        self.branch(&rcond);self.label(&rcond);
                        let r_i=self.new_reg();self.instruction(format!("{} = load i64, ptr {}",r_i,i_ptr));
                        let r_test=self.new_reg();self.instruction(format!("{} = icmp ult i64 {}, {}",r_test,r_i,times));
                        self.instruction(format!("br i1 {}, label %{}, label %{}",r_test,rbody,rend));self.terminated=true;
                        self.label(&rbody);
                        let offset=self.new_reg();self.instruction(format!("{} = mul i64 {}, {}",offset,r_i,unit));
                        let dst=self.new_reg();self.instruction(format!("{} = getelementptr i8, ptr {}, i64 {}",dst,buffer,offset));
                        self.instruction(format!("call ptr @memcpy(ptr {}, ptr {}, i64 {})",dst,text.operand,unit));
                        let r_next=self.new_reg();self.instruction(format!("{} = add i64 {}, 1",r_next,r_i));
                        self.instruction(format!("store i64 {}, ptr {}",r_next,i_ptr));
                        self.branch(&rcond);
                        self.label(&rend);
                        let tail=self.new_reg();self.instruction(format!("{} = getelementptr i8, ptr {}, i64 {}",tail,buffer,total));
                        self.instruction(format!("store i8 0, ptr {}",tail));
                        return Ok(Value{ty:Type::Text,operand:buffer});
                    }
                    "استبدل" if args.len()==3=>{
                        let source=self.generate_expr(&args[0])?;self.requires(&source,Type::Text,"استبدل")?;
                        let from=self.generate_expr(&args[1])?;self.requires(&from,Type::Text,"استبدل")?;
                        let to=self.generate_expr(&args[2])?;self.requires(&to,Type::Text,"استبدل")?;
                        let from_len=self.new_reg();self.instruction(format!("{} = call i64 @strlen(ptr {})",from_len,from.operand));
                        let from_ok=self.new_reg();self.instruction(format!("{} = icmp ugt i64 {}, 0",from_ok,from_len));
                        self.reject_unless(from_ok,"خطأ: لا يجوز أن يكون النص المستبدَل فارغًا");
                        let to_len=self.new_reg();self.instruction(format!("{} = call i64 @strlen(ptr {})",to_len,to.operand));
                        let source_len=self.new_reg();self.instruction(format!("{} = call i64 @strlen(ptr {})",source_len,source.operand));
                        let hits_ptr=self.new_reg();self.entry_alloca(format!("{} = alloca i64",hits_ptr));
                        self.instruction(format!("store i64 0, ptr {}",hits_ptr));
                        let scan_ptr=self.new_reg();self.entry_alloca(format!("{} = alloca ptr",scan_ptr));
                        self.instruction(format!("store ptr {}, ptr {}",source.operand,scan_ptr));
                        let ccond=self.new_label("repl.count");let cstep=self.new_label("repl.count.step");let cdone=self.new_label("repl.alloc");
                        self.branch(&ccond);self.label(&ccond);
                        let cur=self.new_reg();self.instruction(format!("{} = load ptr, ptr {}",cur,scan_ptr));
                        let hit=self.new_reg();self.instruction(format!("{} = call ptr @strstr(ptr {}, ptr {})",hit,cur,from.operand));
                        let miss=self.new_reg();self.instruction(format!("{} = icmp eq ptr {}, null",miss,hit));
                        self.instruction(format!("br i1 {}, label %{}, label %{}",miss,cdone,cstep));self.terminated=true;
                        self.label(&cstep);
                        let old=self.new_reg();self.instruction(format!("{} = load i64, ptr {}",old,hits_ptr));
                        let inc=self.new_reg();self.instruction(format!("{} = add i64 {}, 1",inc,old));
                        self.instruction(format!("store i64 {}, ptr {}",inc,hits_ptr));
                        let advanced=self.new_reg();self.instruction(format!("{} = getelementptr i8, ptr {}, i64 {}",advanced,hit,from_len));
                        self.instruction(format!("store ptr {}, ptr {}",advanced,scan_ptr));
                        self.branch(&ccond);
                        self.label(&cdone);
                        let hits=self.new_reg();self.instruction(format!("{} = load i64, ptr {}",hits,hits_ptr));
                        let growth=self.new_reg();self.instruction(format!("{} = sub i64 {}, {}",growth,to_len,from_len));
                        let change=self.new_reg();self.instruction(format!("{} = mul i64 {}, {}",change,hits,growth));
                        let new_len=self.new_reg();self.instruction(format!("{} = add i64 {}, {}",new_len,source_len,change));
                        let room=self.new_reg();self.instruction(format!("{} = add i64 {}, 1",room,new_len));
                        let buffer=self.new_reg();self.instruction(format!("{} = call ptr @lisan_alloc(i64 {})",buffer,room));
                        self.instruction(format!("store ptr {}, ptr {}",source.operand,scan_ptr));
                        let out_ptr=self.new_reg();self.entry_alloca(format!("{} = alloca i64",out_ptr));
                        self.instruction(format!("store i64 0, ptr {}",out_ptr));
                        let fcond=self.new_label("repl.fill");let fbody=self.new_label("repl.fill.body");let fend=self.new_label("repl.fill.end");
                        self.branch(&fcond);self.label(&fcond);
                        let cursor=self.new_reg();self.instruction(format!("{} = load ptr, ptr {}",cursor,scan_ptr));
                        let found=self.new_reg();self.instruction(format!("{} = call ptr @strstr(ptr {}, ptr {})",found,cursor,from.operand));
                        let none=self.new_reg();self.instruction(format!("{} = icmp eq ptr {}, null",none,found));
                        self.instruction(format!("br i1 {}, label %{}, label %{}",none,fend,fbody));self.terminated=true;
                        self.label(&fbody);
                        let cursor_int=self.new_reg();self.instruction(format!("{} = ptrtoint ptr {} to i64",cursor_int,cursor));
                        let found_int=self.new_reg();self.instruction(format!("{} = ptrtoint ptr {} to i64",found_int,found));
                        let span=self.new_reg();self.instruction(format!("{} = sub i64 {}, {}",span,found_int,cursor_int));
                        let out_now=self.new_reg();self.instruction(format!("{} = load i64, ptr {}",out_now,out_ptr));
                        let dst_a=self.new_reg();self.instruction(format!("{} = getelementptr i8, ptr {}, i64 {}",dst_a,buffer,out_now));
                        self.instruction(format!("call ptr @memcpy(ptr {}, ptr {}, i64 {})",dst_a,cursor,span));
                        let after_chunk=self.new_reg();self.instruction(format!("{} = add i64 {}, {}",after_chunk,out_now,span));
                        let dst_b=self.new_reg();self.instruction(format!("{} = getelementptr i8, ptr {}, i64 {}",dst_b,buffer,after_chunk));
                        self.instruction(format!("call ptr @memcpy(ptr {}, ptr {}, i64 {})",dst_b,to.operand,to_len));
                        let after_repl=self.new_reg();self.instruction(format!("{} = add i64 {}, {}",after_repl,after_chunk,to_len));
                        self.instruction(format!("store i64 {}, ptr {}",after_repl,out_ptr));
                        let next_scan=self.new_reg();self.instruction(format!("{} = getelementptr i8, ptr {}, i64 {}",next_scan,found,from_len));
                        self.instruction(format!("store ptr {}, ptr {}",next_scan,scan_ptr));
                        self.branch(&fcond);
                        self.label(&fend);
                        let rest=self.new_reg();self.instruction(format!("{} = load ptr, ptr {}",rest,scan_ptr));
                        let rest_len=self.new_reg();self.instruction(format!("{} = call i64 @strlen(ptr {})",rest_len,rest));
                        let out_final=self.new_reg();self.instruction(format!("{} = load i64, ptr {}",out_final,out_ptr));
                        let dst_c=self.new_reg();self.instruction(format!("{} = getelementptr i8, ptr {}, i64 {}",dst_c,buffer,out_final));
                        self.instruction(format!("call ptr @memcpy(ptr {}, ptr {}, i64 {})",dst_c,rest,rest_len));
                        let closed=self.new_reg();self.instruction(format!("{} = add i64 {}, {}",closed,out_final,rest_len));
                        let zero=self.new_reg();self.instruction(format!("{} = getelementptr i8, ptr {}, i64 {}",zero,buffer,closed));
                        self.instruction(format!("store i8 0, ptr {}",zero));
                        return Ok(Value{ty:Type::Text,operand:buffer});
                    }
                    "مفاتيح" if args.len()==1=>{
                        let m=self.generate_expr(&args[0])?;
                        self.requires(&m,Type::Map,"مفاتيح")?;
                        let (count,keys,_,_)=self.map_parts(&m);
                        let first=self.new_reg();self.instruction(format!("{} = insertvalue {{ i64, ptr }} poison, i64 {}, 0",first,count));
                        let built=self.new_reg();self.instruction(format!("{} = insertvalue {{ i64, ptr }} {}, ptr {}, 1",built,first,keys));
                        return Ok(Value{ty:Type::TextList,operand:built});
                    }
                    "قيم" if args.len()==1=>{
                        let m=self.generate_expr(&args[0])?;
                        self.requires(&m,Type::Map,"قيم")?;
                        let (count,_,values,_)=self.map_parts(&m);
                        let slots=self.new_reg();self.instruction(format!("{} = mul i64 {}, 8",slots,count));
                        let arr=self.new_reg();self.instruction(format!("{} = call ptr @lisan_alloc(i64 {})",arr,slots));
                        let idx_ptr=self.new_reg();self.entry_alloca(format!("{} = alloca i64",idx_ptr));
                        self.instruction(format!("store i64 0, ptr {}",idx_ptr));
                        let vcond=self.new_label("map.values");let vbody=self.new_label("map.values.body");let vend=self.new_label("map.values.end");
                        self.branch(&vcond);self.label(&vcond);
                        let vi=self.new_reg();self.instruction(format!("{} = load i64, ptr {}",vi,idx_ptr));
                        let vmore=self.new_reg();self.instruction(format!("{} = icmp ult i64 {}, {}",vmore,vi,count));
                        self.instruction(format!("br i1 {}, label %{}, label %{}",vmore,vbody,vend));self.terminated=true;
                        self.label(&vbody);
                        let vslot=self.new_reg();self.instruction(format!("{} = getelementptr ptr, ptr {}, i64 {}",vslot,values,vi));
                        let vptr=self.new_reg();self.instruction(format!("{} = load ptr, ptr {}",vptr,vslot));
                        let num=self.new_reg();self.instruction(format!("{} = call double @lisan_value_as_num(ptr {})",num,vptr));
                        let out_slot=self.new_reg();self.instruction(format!("{} = getelementptr double, ptr {}, i64 {}",out_slot,arr,vi));
                        self.instruction(format!("store double {}, ptr {}",num,out_slot));
                        let vnext=self.new_reg();self.instruction(format!("{} = add i64 {}, 1",vnext,vi));
                        self.instruction(format!("store i64 {}, ptr {}",vnext,idx_ptr));
                        self.branch(&vcond);
                        self.label(&vend);
                        let vfirst=self.new_reg();self.instruction(format!("{} = insertvalue {{ i64, ptr }} poison, i64 {}, 0",vfirst,count));
                        let vbuilt=self.new_reg();self.instruction(format!("{} = insertvalue {{ i64, ptr }} {}, ptr {}, 1",vbuilt,vfirst,arr));
                        return Ok(Value{ty:Type::NumberList,operand:vbuilt});
                    }
                    "نوع" if args.len()==1=>{
                        let v=self.generate_expr(&args[0])?;
                        let name=match v.ty {Type::Instance(k)=>self.module.classes[k].name.clone(),Type::Number=>"عدد".to_string(),Type::Boolean=>"منطقي".to_string(),Type::Text=>"نص".to_string(),Type::NumberList=>"قائمة أرقام".to_string(),Type::TextList=>"قائمة نصوص".to_string(),Type::Map=>"قاموس".to_string(),Type::Dynamic=>"قيمة".to_string()};
                        let sym=self.module.intern_text(&name);
                        return Ok(Value{ty:Type::Text,operand:format!("@{}",sym)});
                    }
                    "نص" if args.len()==1=>{
                        let v=self.generate_expr(&args[0])?;return self.convert_to_text(v);
                    }
                    "أضف" if args.len()==2=>{
                        let list=self.generate_expr(&args[0])?;
                        let element_type=match list.ty {Type::NumberList=>Type::Number,Type::TextList=>Type::Text,_=>return Err("أضف تتطلب قائمة أرقام أو قائمة نصوص".into())};
                        let item=self.generate_expr(&args[1])?;
                        self.requires(&item,element_type,"عنصر أضف")?;
                        let (length,data)=self.list_length_and_data(&list);
                        let grown=self.new_reg();self.instruction(format!("{} = add i64 {}, 1",grown,length));
                        let bytes=self.new_reg();self.instruction(format!("{} = mul i64 {}, 8",bytes,grown));
                        let arr=self.new_reg();self.instruction(format!("{} = call ptr @lisan_alloc(i64 {})",arr,bytes));
                        let copy_bytes=self.new_reg();self.instruction(format!("{} = mul i64 {}, 8",copy_bytes,length));
                        self.instruction(format!("call ptr @memcpy(ptr {}, ptr {}, i64 {})",arr,data,copy_bytes));
                        let slot=self.new_reg();self.instruction(format!("{} = getelementptr {}, ptr {}, i64 {}",slot,element_type.llvm(),arr,length));
                        self.instruction(format!("store {} {}, ptr {}",element_type.llvm(),item.operand,slot));
                        let first=self.new_reg();self.instruction(format!("{} = insertvalue {{ i64, ptr }} poison, i64 {}, 0",first,grown));
                        let built=self.new_reg();self.instruction(format!("{} = insertvalue {{ i64, ptr }} {}, ptr {}, 1",built,first,arr));
                        return Ok(Value{ty:list.ty,operand:built});
                    }
                    "ادمج" if args.len()==2=>{
                        let list=self.generate_expr(&args[0])?;
                        self.requires(&list,Type::TextList,"ادمج")?;
                        let sep=self.generate_expr(&args[1])?;
                        self.requires(&sep,Type::Text,"فاصل ادمج")?;
                        let (length,data)=self.list_length_and_data(&list);
                        let sep_len=self.new_reg();self.instruction(format!("{} = call i64 @strlen(ptr {})",sep_len,sep.operand));
                        let total_ptr=self.new_reg();self.entry_alloca(format!("{} = alloca i64",total_ptr));
                        self.instruction(format!("store i64 1, ptr {}",total_ptr));
                        let idx_ptr=self.new_reg();self.entry_alloca(format!("{} = alloca i64",idx_ptr));
                        self.instruction(format!("store i64 0, ptr {}",idx_ptr));
                        let mcond=self.new_label("join.measure");let mbody=self.new_label("join.measure.body");let mend=self.new_label("join.alloc");
                        self.branch(&mcond);self.label(&mcond);
                        let m_index=self.new_reg();self.instruction(format!("{} = load i64, ptr {}",m_index,idx_ptr));
                        let m_test=self.new_reg();self.instruction(format!("{} = icmp ult i64 {}, {}",m_test,m_index,length));
                        self.instruction(format!("br i1 {}, label %{}, label %{}",m_test,mbody,mend));self.terminated=true;
                        self.label(&mbody);
                        let m_slot=self.new_reg();self.instruction(format!("{} = getelementptr ptr, ptr {}, i64 {}",m_slot,data,m_index));
                        let m_text=self.new_reg();self.instruction(format!("{} = load ptr, ptr {}",m_text,m_slot));
                        let m_len=self.new_reg();self.instruction(format!("{} = call i64 @strlen(ptr {})",m_len,m_text));
                        let m_acc=self.new_reg();self.instruction(format!("{} = load i64, ptr {}",m_acc,total_ptr));
                        let m_sum=self.new_reg();self.instruction(format!("{} = add i64 {}, {}",m_sum,m_acc,m_len));
                        let m_next=self.new_reg();self.instruction(format!("{} = add i64 {}, 1",m_next,m_index));
                        self.instruction(format!("store i64 {}, ptr {}",m_next,idx_ptr));
                        let m_more=self.new_reg();self.instruction(format!("{} = icmp ult i64 {}, {}",m_more,m_next,length));
                        let m_extra=self.new_reg();self.instruction(format!("{} = select i1 {}, i64 {}, i64 0",m_extra,m_more,sep_len));
                        let m_total=self.new_reg();self.instruction(format!("{} = add i64 {}, {}",m_total,m_sum,m_extra));
                        self.instruction(format!("store i64 {}, ptr {}",m_total,total_ptr));
                        self.branch(&mcond);
                        self.label(&mend);
                        let need=self.new_reg();self.instruction(format!("{} = load i64, ptr {}",need,total_ptr));
                        let buffer=self.new_reg();self.instruction(format!("{} = call ptr @lisan_alloc(i64 {})",buffer,need));
                        self.instruction(format!("store i8 0, ptr {}",buffer));
                        self.instruction(format!("store i64 0, ptr {}",idx_ptr));
                        let fcond=self.new_label("join.fill");let fbody=self.new_label("join.fill.body");let fend=self.new_label("join.fill.end");
                        self.branch(&fcond);self.label(&fcond);
                        let f_index=self.new_reg();self.instruction(format!("{} = load i64, ptr {}",f_index,idx_ptr));
                        let f_test=self.new_reg();self.instruction(format!("{} = icmp ult i64 {}, {}",f_test,f_index,length));
                        self.instruction(format!("br i1 {}, label %{}, label %{}",f_test,fbody,fend));self.terminated=true;
                        self.label(&fbody);
                        let f_slot=self.new_reg();self.instruction(format!("{} = getelementptr ptr, ptr {}, i64 {}",f_slot,data,f_index));
                        let f_text=self.new_reg();self.instruction(format!("{} = load ptr, ptr {}",f_text,f_slot));
                        let joined=self.new_reg();self.instruction(format!("{} = call ptr @strcat(ptr {}, ptr {})",joined,buffer,f_text));
                        let f_next=self.new_reg();self.instruction(format!("{} = add i64 {}, 1",f_next,f_index));
                        self.instruction(format!("store i64 {}, ptr {}",f_next,idx_ptr));
                        let f_more=self.new_reg();self.instruction(format!("{} = icmp ult i64 {}, {}",f_more,f_next,length));
                        let f_done=self.new_label("join.sep");let f_skip=self.new_label("join.next");
                        self.instruction(format!("br i1 {}, label %{}, label %{}",f_more,f_done,f_skip));self.terminated=true;
                        self.label(&f_done);
                        let glued=self.new_reg();self.instruction(format!("{} = call ptr @strcat(ptr {}, ptr {})",glued,buffer,sep.operand));
                        self.branch(&f_skip);
                        self.label(&f_skip);
                        self.branch(&fcond);
                        self.label(&fend);
                        return Ok(Value{ty:Type::Text,operand:buffer});
                    }
                    _=>{}
                }
                if !matches!(name.as_str(),"تسلسلي_اطبع"|"اطبع"|"ادخل"|"تسلسلي_ابدأ"|"تسلسلي_متاح"|"اقرأ_سطر"|"تأخير"|"انتظر_ملي") {
                    if let Some(folded)=self.fold_literal_builtin(name,args){return Ok(folded);}
                }
                let (fun_arity,fun_defaults)=self.module.functions.get(name).map(|(_,f)|(f.params.len(),f.defaults.clone())).ok_or_else(|| format!("الدالة '{}' غير معرّفة (قد تكون من وحدة مستوردة أو دالة مدمجة لم تُترجم)", name))?;
                let mut call_args: Vec<Expr> = args.to_vec();
                if call_args.len() < fun_arity {
                    for i in call_args.len()..fun_arity {
                        match fun_defaults.get(i).and_then(|d| d.clone()) {
                            Some(d)=>call_args.push(d),
                            None=>return Err(format!("الدالة '{}' تتوقع {} معاملات", name, fun_arity)),
                        }
                    }
                }
                if call_args.len() != fun_arity { return Err(format!("الدالة '{}' تتوقع {} معاملات", name, fun_arity)); }
                let mut values = Vec::with_capacity(call_args.len()); for arg in &call_args { values.push(self.generate_expr(arg)?); } let arg_types: Vec<Type> = values.iter().map(|v| v.ty).collect(); let (symbol, ret_ty) = self.module.specialize(name, &arg_types)?; let operands: Vec<String> = values.iter().map(|v| format!("{} {}", v.ty.llvm(), v.operand)).collect(); let reg = self.new_reg(); self.instruction(format!("{} = call {} @{}({})", reg, ret_ty.llvm(), symbol, operands.join(", "))); Ok(Value { ty: ret_ty, operand: reg })
            }
            Expr::GetProperty(target,field)=>{
                let recv=self.generate_expr(target)?;
                let cid=match recv.ty {Type::Instance(k)=>k,_=>return Err(format!("الوصول إلى الحقل '{}' مدعوم فقط لكائنات الأصناف في المترجم الأصلي",field))};
                let (index,fty)=self.field_of(cid,field)?;
                let cname=self.module.classes[cid].name.clone();
                let gep=self.new_reg();self.instruction(format!("{} = getelementptr %class.{}, ptr {}, i32 0, i32 {}",gep,cid,recv.operand,index));
                let value=self.new_reg();self.instruction(format!("{} = load {}, ptr {}",value,fty.llvm(),gep));
                Ok(Value{ty:fty,operand:value})
            }
            Expr::SetProperty(target,field,value)=>{
                let recv=self.generate_expr(target)?;
                let cid=match recv.ty {Type::Instance(k)=>k,_=>return Err(format!("إسناد الحقل '{}' مدعوم فقط لكائنات الأصناف في المترجم الأصلي",field))};
                let (index,fty)=self.field_of(cid,field)?;
                let val=self.generate_expr(value)?;
                if val.ty!=fty {return Err(format!("حقل '{}' من نوع {}، لكن القيمة {}",field,fty.arabic(),val.ty.arabic()));}
                let cname=self.module.classes[cid].name.clone();
                let gep=self.new_reg();self.instruction(format!("{} = getelementptr %class.{}, ptr {}, i32 0, i32 {}",gep,cid,recv.operand,index));
                self.instruction(format!("store {} {}, ptr {}",fty.llvm(),val.operand,gep));
                Ok(val)
            }
            Expr::MethodCall(target,method,args)=>{
                if let Expr::Variable(n)=target.unwrap_spanned() {
                    if self.module.module_aliases.contains(n) {
                        let call=Expr::Call(method.clone(), args.to_vec());
                        return self.generate_expr(&call);
                    }
                }
                let recv=self.generate_expr(target)?;
                let m=method.as_str();
                match recv.ty {
                    Type::Map=>{
                        if (m=="طول"||m=="حجم") && args.is_empty() {
                            let (count,_,_,_)=self.map_parts(&recv);
                            let d=self.new_reg();self.instruction(format!("{} = uitofp i64 {} to double",d,count));
                            return Ok(Value{ty:Type::Number,operand:d});
                        }
                        if (m=="يحتوي"||m=="تحتوي") && args.len()==1 {
                            let key=self.generate_expr(&args[0])?;
                            self.requires(&key,Type::Text,"مفتاح القاموس")?;
                            let (_slot,found)=self.map_lookup(&recv,&key)?;
                            return Ok(Value{ty:Type::Boolean,operand:found});
                        }
                        return Err(format!("الطريقة '{}' غير مدعومة للقواميس في المترجم الأصلي",m));
                    }
                    Type::NumberList|Type::TextList=>{
                        if (m=="طول"||m=="حجم") && args.is_empty() {
                            let (len,_data)=self.list_length_and_data(&recv);
                            let d=self.new_reg();self.instruction(format!("{} = uitofp i64 {} to double",d,len));
                            return Ok(Value{ty:Type::Number,operand:d});
                        }
                        if m=="مجموع" && args.is_empty() && recv.ty==Type::NumberList {
                            let (len,data)=self.list_length_and_data(&recv);
                            let acc_ptr=self.new_reg();self.entry_alloca(format!("{} = alloca double",acc_ptr));
                            self.instruction(format!("store double 0.0, ptr {}",acc_ptr));
                            let idx_ptr=self.new_reg();self.entry_alloca(format!("{} = alloca i64",idx_ptr));
                            self.instruction(format!("store i64 0, ptr {}",idx_ptr));
                            let cond=self.new_label("list.sum.cond");let body=self.new_label("list.sum.body");let done=self.new_label("list.sum.end");
                            self.branch(&cond);self.label(&cond);
                            let i=self.new_reg();self.instruction(format!("{} = load i64, ptr {}",i,idx_ptr));
                            let more=self.new_reg();self.instruction(format!("{} = icmp ult i64 {}, {}",more,i,len));
                            self.instruction(format!("br i1 {}, label %{}, label %{}",more,body,done));self.terminated=true;
                            self.label(&body);
                            let slot=self.new_reg();self.instruction(format!("{} = getelementptr double, ptr {}, i64 {}",slot,data,i));
                            let item=self.new_reg();self.instruction(format!("{} = load double, ptr {}",item,slot));
                            let acc=self.new_reg();self.instruction(format!("{} = load double, ptr {}",acc,acc_ptr));
                            let sum=self.new_reg();self.instruction(format!("{} = fadd double {}, {}",sum,acc,item));
                            self.instruction(format!("store double {}, ptr {}",sum,acc_ptr));
                            let nxt=self.new_reg();self.instruction(format!("{} = add i64 {}, 1",nxt,i));
                            self.instruction(format!("store i64 {}, ptr {}",nxt,idx_ptr));
                            self.branch(&cond);
                            self.label(&done);
                            let out=self.new_reg();self.instruction(format!("{} = load double, ptr {}",out,acc_ptr));
                            return Ok(Value{ty:Type::Number,operand:out});
                        }
                        return Err(format!("الطريقة '{}' غير مدعومة للقوائم في المترجم الأصلي",m));
                    }
                    Type::Text=>{
                        if (m=="طول"||m=="حجم") && args.is_empty() {
                            let n=self.new_reg();self.instruction(format!("{} = call i64 @strlen(ptr {})",n,recv.operand));
                            let d=self.new_reg();self.instruction(format!("{} = uitofp i64 {} to double",d,n));
                            return Ok(Value{ty:Type::Number,operand:d});
                        }
                        if (m=="يحتوي"||m=="تحتوي") && args.len()==1 {
                            let needle=self.generate_expr(&args[0])?;
                            self.requires(&needle,Type::Text,"نص البحث")?;
                            let hit=self.new_reg();self.instruction(format!("{} = call ptr @strstr(ptr {}, ptr {})",hit,recv.operand,needle.operand));
                            let isnull=self.new_reg();self.instruction(format!("{} = icmp eq ptr {}, null",isnull,hit));
                            let found=self.new_reg();self.instruction(format!("{} = xor i1 {}, true",found,isnull));
                            return Ok(Value{ty:Type::Boolean,operand:found});
                        }
                        return Err(format!("الطريقة '{}' غير مدعومة للنصوص في المترجم الأصلي",m));
                    }
                    _=>{}
                }
                let cid=match recv.ty {Type::Instance(k)=>k,_=>return Err(format!("استدعاء الطريقة '{}' مدعوم فقط لكائنات الأصناف في المترجم الأصلي",method))};
                let cname=self.module.classes[cid].name.clone();
                let mut key=format!("{}::{}",cname,method);
                let mut probe=cid;
                while !self.module.functions.contains_key(&key) {
                    match self.module.classes[probe].parent {
                        Some(p)=>{probe=p;key=format!("{}::{}",self.module.classes[probe].name,method);}
                        None=>return Err(format!("الطريقة '{}' غير معروفة في الصنف '{}'",method,cname)),
                    }
                }
                let mut values=Vec::new(); for a in args {values.push(self.generate_expr(a)?);}
                let mut sig=vec![Type::Instance(cid)]; sig.extend(values.iter().map(|v|v.ty));
                let (symbol,ret_ty)=self.module.specialize(&key,&sig)?;
                let mut operands=vec![format!("ptr {}",recv.operand)];
                for v in &values {operands.push(format!("{} {}",v.ty.llvm(),v.operand));}
                let reg=self.new_reg();
                self.instruction(format!("{} = call {} @{}({})",reg,ret_ty.llvm(),symbol,operands.join(", ")));
                Ok(Value{ty:ret_ty,operand:reg})
            }
                Expr::FString(parts)=>{
                    let mut segs:Vec<String>=Vec::new();
                    for p in parts {
                        let v=self.generate_expr(p)?;
                        if v.ty==Type::Text { segs.push(v.operand); }
                        else if v.ty==Type::Number {
                            let r=self.new_reg();
                            self.instruction(format!("{} = call ptr @lisan_num_text(double {})",r,v.operand));
                            segs.push(r);
                        } else { return Err("قيمة داخل نص غير مدعومة في المترجم الالي".into()); }
                    }
                    if segs.is_empty() {
                        let sym=self.module.intern_text("");
                        return Ok(Value{ty:Type::Text,operand:format!("@{}",sym)});
                    }
                    if segs.len()==1 { return Ok(Value{ty:Type::Text,operand:segs[0].clone()}); }
                    let mut total=self.new_reg();
                    self.instruction(format!("{} = add i64 0, 0",total));
                    let mut lens:Vec<String>=Vec::new();
                    for s in segs.iter() {
                        let l=self.new_reg();
                        self.instruction(format!("{} = call i64 @strlen(ptr {})",l,s));
                        let n=self.new_reg();
                        self.instruction(format!("{} = add i64 {}, {}",n,total,l));
                        total=n; lens.push(l);
                    }
                    let room=self.new_reg();
                    self.instruction(format!("{} = add i64 {}, 1",room,total));
                    let buf=self.new_reg();
                    self.instruction(format!("{} = call ptr @lisan_alloc(i64 {})",buf,room));
                    let mut off=self.new_reg();
                    self.instruction(format!("{} = add i64 0, 0",off));
                    for i in 0..segs.len() {
                        let dst=self.new_reg();
                        self.instruction(format!("{} = getelementptr i8, ptr {}, i64 {}",dst,buf,off));
                        self.instruction(format!("call ptr @memcpy(ptr {}, ptr {}, i64 {})",dst,segs[i],lens[i]));
                        let n=self.new_reg();
                        self.instruction(format!("{} = add i64 {}, {}",n,off,lens[i]));
                        off=n;
                    }
                    let z=self.new_reg();
                    self.instruction(format!("{} = getelementptr i8, ptr {}, i64 {}",z,buf,off));
                    self.instruction(format!("store i8 0, ptr {}",z));
                    Ok(Value{ty:Type::Text,operand:buf})
                }
            _=>Err("هذه البنية لم تُنفّذ بعد في المترجم الأصلي (القواميس أو القيم الفارغة)".into())
        }
    }
    fn statements(&mut self,stmts:&[Stmt])->Result<(),String>{
        for s in stmts {if self.terminated {break;}self.statement(s)?;} Ok(())
    }
    fn statement(&mut self,stmt:&Stmt)->Result<(),String>{
        match stmt {
            Stmt::Spanned(inner, _, _) => self.statement(inner),
            Stmt::Let(n,e)=>{let v=self.generate_expr(e)?;self.register(n,v)},
            Stmt::Expr(e)=>{self.generate_expr(e)?;Ok(())},
            Stmt::Print(e)=>{
                let value=self.generate_expr(e)?;
                match value.ty {
                    Type::Number=>{let t=self.new_reg();self.instruction(format!("{} = call ptr @lisan_num_text(double {})",t,value.operand));self.instruction(format!("call i32 @puts(ptr {})",t));}
                    Type::Text=>self.instruction(format!("call i32 @puts(ptr {})",value.operand)),
                    Type::NumberList=>return Err("اطبع لا تدعم طباعة قائمة كاملة مباشرة؛ استخدم لكل".into()),
                    Type::TextList=>return Err("اطبع لا تدعم طباعة قائمة نصوص مباشرة؛ استخدم لكل".into()),
                    Type::Instance(_)=>return Err("اطبع لا تدعم طباعة كائن صنف مباشرة؛ اطبع أحد حقوله أو استخدم دالة".into()),
                    Type::Map=>{
                        let text=self.map_to_text(&value)?;
                        self.instruction(format!("call i32 @puts(ptr {})",text.operand));
                    }
                    Type::Dynamic=>{
                        let text=self.new_reg();
                        self.instruction(format!("{} = call ptr @lisan_value_as_text(ptr {})",text,value.operand));
                        self.instruction(format!("call i32 @puts(ptr {})",text));
                    }
                    Type::Boolean=>{
                        let reg=self.new_reg();
                        self.instruction(format!("{} = select i1 {}, ptr @.true_text, ptr @.false_text",reg,value.operand));
                        self.instruction(format!("call i32 @puts(ptr {})",reg));
                    }
                }
                Ok(())
            }
            Stmt::Block(block)=>self.scope(|this|this.statements(block)),
            Stmt::If(condition,yes,no)=>{
                let cond=self.generate_expr(condition)?;self.requires(&cond,Type::Boolean,"شرط إذا")?;
                let yes_label=self.new_label("if.yes");let no_label=self.new_label("if.no");let end_label=self.new_label("if.end");
                self.instruction(format!("br i1 {}, label %{}, label %{}",cond.operand,yes_label,no_label));self.terminated=true;
                self.label(&yes_label);self.scope(|this|this.statements(yes))?;
                if !self.terminated {self.branch(&end_label);}
                self.label(&no_label);
                if let Some(no)=no {self.scope(|this|this.statements(no))?;}
                if !self.terminated {self.branch(&end_label);}
                self.label(&end_label);Ok(())
            }
            Stmt::While(condition,body)=>{
                let cond_label=self.new_label("while.cond");let body_label=self.new_label("while.body");let end_label=self.new_label("while.end");
                self.branch(&cond_label); self.label(&cond_label);
                let cond=self.generate_expr(condition)?;self.requires(&cond,Type::Boolean,"شرط بينما")?;
                self.instruction(format!("br i1 {}, label %{}, label %{}",cond.operand,body_label,end_label)); self.terminated=true;
                self.label(&body_label);self.loops.push(LoopTarget{continue_label:cond_label.clone(),break_label:end_label.clone()});
                let result=self.scope(|this|this.statements(body));self.loops.pop();result?;
                if !self.terminated {self.branch(&cond_label);}self.label(&end_label);Ok(())
            }
            Stmt::Break=>{let label=self.loops.last().ok_or("توقف خارج حلقة")?.break_label.clone();self.branch(&label);Ok(())},
            Stmt::Continue=>{let label=self.loops.last().ok_or("تابع خارج حلقة")?.continue_label.clone();self.branch(&label);Ok(())},
           Stmt::Return(result) => { if !self.in_function { return Err("لا يمكن استخدام أرجع خارج دالة".into()); } let result = match result { Some(expr) => self.generate_expr(expr)?, None => Value { ty: Type::Number, operand: "0.0".into() }, }; if let Some(expected) = self.return_type { self.requires(&result, expected, "قيمة الإرجاع يجب أن تطابق نوع إرجاع الدالة")?; } else { self.return_type = Some(result.ty); } self.instruction(format!("ret {} {}", result.ty.llvm(), result.operand)); self.terminated = true; Ok(()) }
            Stmt::Function(_)=>Err("تعريف دالة داخل كتلة غير مدعوم في المترجم الأصلي".into()),
            Stmt::Import(_)=>Err("الاستيراد المتداخل غير مسموح".into()),
            Stmt::ForEach(name,iterable,body)=>self.for_each(name,iterable,body),
            Stmt::Match { target, cases, default_case } => {
                let target_val = self.generate_expr(target)?;
                let end_label = self.new_label("match.end");
                for (case_expr, case_body) in cases {
                    let next_case_label = self.new_label("match.next");
                    let case_val = self.generate_expr(case_expr)?;
                    let is_match = self.compare_equality(&target_val, &case_val)?;
                    let case_body_label = self.new_label("match.case");
                    self.instruction(format!("br i1 {}, label %{}, label %{}", is_match.operand, case_body_label, next_case_label));
                    self.terminated = true;

                    self.label(&case_body_label);
                    self.scope(|this| this.statements(case_body))?;
                    if !self.terminated { self.branch(&end_label); }

                    self.label(&next_case_label);
                }
                if let Some(default_body) = default_case {
                    self.scope(|this| this.statements(default_body))?;
                }
                if !self.terminated { self.branch(&end_label); }
                self.label(&end_label);
                Ok(())
            }
            Stmt::TryCatch { .. } | Stmt::Throw(_) => Err("معالجة الاستثناءات (حاول/التقط/أخيرًا/ارمِ) غير مدعومة بعد في المترجم الأصلي AOT، وتعمل مع المفسّر".into()),
            Stmt::Class(_) => Err("الأصناف وهياكل البيانات الكائنية غير مدعومة بعد في مترجم الآلة الأصلي AOT، وتعمل مع المفسّر وآلة البايت كود".into()),
            Stmt::ImportModule { .. } | Stmt::FromImport { .. } | Stmt::LetUnpack(..) | Stmt::ForEachUnpack(..) | Stmt::With { .. } => Err("هذه البنية غير مدعومة بعد في المترجم الأصلي AOT، وتعمل مع المفسّر".into()),
        }
    }
    fn compare_equality(&mut self, a: &Value, b: &Value) -> Result<Value, String> {
        if a.ty == Type::Text && b.ty == Type::Text {
            let cmp = self.new_reg();
            self.instruction(format!("{} = call i32 @strcmp(ptr {}, ptr {})", cmp, a.operand, b.operand));
            let out = self.new_reg();
            self.instruction(format!("{} = icmp eq i32 {}, 0", out, cmp));
            return Ok(Value { ty: Type::Boolean, operand: out });
        }
        if a.ty != b.ty {
            return Err("لا يجوز خلط الأنواع في جملة اختر".into());
        }
        let (cmd, llvm_ty) = match a.ty {
            Type::Number => ("fcmp oeq", "double"),
            Type::Boolean => ("icmp eq", "i1"),
            _ => return Err("المقارنة في جملة اختر مدعومة فقط للأعداد والنصوص والقيم المنطقية".into()),
        };
        let reg = self.new_reg();
        self.instruction(format!("{} = {} {} {}, {}", reg, cmd, llvm_ty, a.operand, b.operand));
        Ok(Value { ty: Type::Boolean, operand: reg })
    }
}

struct ClassInfo { name:String, fields:Vec<(String,Type)>, layout_done:bool, ctor:Option<Function>, parent:Option<usize> }
struct Module { strings: Vec<(String,Vec<u8>)>, functions: HashMap<String, (usize, Function)>, specializations: HashMap<(String, Vec<Type>), (String, Type)>, emitted_functions: Vec<String>, needs_pow:bool, intrinsics:std::collections::HashSet<String>, classes: Vec<ClassInfo>, class_index: HashMap<String,usize>, type_defs: Vec<String>, module_aliases: std::collections::HashSet<String> }
impl Module {
    fn new() -> Self { Self { strings: Vec::new(), functions: HashMap::new(), specializations: HashMap::new(), emitted_functions: Vec::new(), needs_pow: false, intrinsics: std::collections::HashSet::new(), classes: Vec::new(), class_index: HashMap::new(), type_defs: Vec::new(), module_aliases: std::collections::HashSet::new() } }
    fn intern_text(&mut self, value:&str)->String {
        let sym=format!(".text_{}",self.strings.len());
        let mut bytes=value.as_bytes().to_vec(); bytes.push(0);
        self.strings.push((sym.clone(),bytes));sym
    }
    fn specialize(&mut self, name: &str, arg_types: &[Type]) -> Result<(String, Type), String> { let key = (name.to_string(), arg_types.to_vec()); if let Some(existing) = self.specializations.get(&key) { return Ok(existing.clone()); } let (fn_index, fun) = self.functions.get(name).cloned().ok_or_else(|| format!("الدالة '{}' غير معرّفة (قد تكون من وحدة مستوردة أو دالة مدمجة لم تُترجم)", name))?; let symbol = if arg_types.iter().all(|t| *t == Type::Number) { format!("lisan_fn_{}", fn_index) } else { let sig = arg_types.iter().map(|t| t.suffix()).collect::<Vec<_>>().join("_"); format!("lisan_fn_{}_{}", fn_index, sig) }; self.specializations.insert(key.clone(), (symbol.clone(), Type::Number)); let (ret_ty, body) = { let mut writer = FunctionWriter::new(self, true); for (i, param) in fun.params.iter().enumerate() { writer.register(param, Value { ty: arg_types.get(i).copied().unwrap_or(Type::Number), operand: format!("%arg{}", i) })?; } writer.statements(&fun.body)?; let ret_ty = writer.return_type.unwrap_or(Type::Number); if !writer.terminated { writer.instruction(format!("ret {} {}", ret_ty.llvm(), ret_ty.default_operand())); } (ret_ty, writer.lines.join("\n")) }; let params = arg_types.iter().enumerate().map(|(i, ty)| format!("{} %arg{}", ty.llvm(), i)).collect::<Vec<_>>().join(", "); let def = format!("define {} @{}({}) {{\n{}\n}}", ret_ty.llvm(), symbol, params, body); self.specializations.insert(key, (symbol.clone(), ret_ty)); self.emitted_functions.push(def); Ok((symbol, ret_ty)) }
}

/// Emit LLVM IR directly from the Lisan AST. This does not call or embed the interpreter.
pub fn generate_llvm(stmts:&[Stmt])->Result<String,String>{
    let mut module=Module::new();
    let mut fn_names: Vec<String> = Vec::new();let mut main_stmts=Vec::new();
    for stmt in stmts {
        match stmt.unwrap_spanned() {
            Stmt::Function(f)=>{
                if module.functions.contains_key(&f.name){return Err(format!("تعريف مكرر للدالة '{}'",f.name));}
                module.functions.insert(f.name.clone(), (fn_names.len(), f.clone())); fn_names.push(f.name.clone());
            }
            Stmt::ImportModule { module: m, alias }=>{
                let name = alias.clone().unwrap_or_else(|| m.clone());
                module.module_aliases.insert(name);
            }
            Stmt::Class(c)=>{
                if module.class_index.contains_key(&c.name){return Err(format!("تعريف مكرر للصنف '{}'",c.name));}
                let parent_id=match &c.parent {
                    Some(p)=>Some(*module.class_index.get(p).ok_or_else(||format!("الصنف الأب '{}' غير معروف ويجب تعريفه قبل الصنف '{}'",p,c.name))?),
                    None=>None,
                };
                let cid=module.classes.len();
                let mut ctor=None;
                for m in &c.methods {
                    let mut f=m.clone();
                    f.params.insert(0,"هذا".to_string());
                    if m.name=="بناء" { ctor=Some(f.clone()); }
                    let key=format!("{}::{}",c.name,m.name);
                    module.functions.insert(key.clone(), (fn_names.len(), f));
                    fn_names.push(key);
                }
                module.classes.push(ClassInfo{name:c.name.clone(), fields:Vec::new(), layout_done:false, ctor, parent:parent_id});
                module.class_index.insert(c.name.clone(), cid);
            }
            _ => main_stmts.push(stmt.clone()),
        }
    }
    let main_fn = { let mut writer = FunctionWriter::new(&mut module, false); writer.statements(&main_stmts)?; if !writer.terminated { writer.instruction("call void @lisan_free_all()"); writer.instruction("ret i32 0"); } format!("define i32 @main() {{\n{}\n}}", writer.lines.join("\n")) }; for fn_name in &fn_names { if fn_name.contains("::") { continue; } if !module.specializations.keys().any(|(n, _)| n == fn_name) { let arity = module.functions[fn_name].1.params.len(); module.specialize(fn_name, &vec![Type::Number; arity])?; } }
    let mut ir=String::from("; Native Lisan: source language compiled to LLVM IR, not interpreted\nsource_filename = \"lisan_native\"\n\n");
    ir.push_str("declare i32 @puts(ptr)\ndeclare i32 @printf(ptr, ...)\ndeclare i32 @snprintf(ptr, i64, ptr, ...)\ndeclare ptr @malloc(i64)\ndeclare void @free(ptr)\ndeclare ptr @strcpy(ptr, ptr)\ndeclare i32 @strncmp(ptr, ptr, i64)
declare ptr @fopen(ptr, ptr)
declare i64 @fwrite(ptr, i64, i64, ptr)
declare i32 @fclose(ptr)
declare i32 @fseek(ptr, i64, i32)
declare i64 @ftell(ptr)
declare i64 @fread(ptr, i64, i64, ptr)\ndeclare ptr @strcat(ptr, ptr)\ndeclare i64 @strlen(ptr)\ndeclare i32 @strcmp(ptr, ptr)\ndeclare ptr @strstr(ptr, ptr)\ndeclare ptr @memcpy(ptr, ptr, i64)\ndeclare void @exit(i32)\ndeclare double @strtod(ptr, ptr)\ndeclare i32 @gettimeofday(ptr, ptr)\ndeclare double @llvm.floor.f64(double)\n");
    for intrinsic in ["fabs","sqrt","round","ceil","trunc"] {if module.intrinsics.contains(intrinsic){ir.push_str(&format!("declare double @llvm.{}.f64(double)\n",intrinsic));}}
    if module.needs_pow {ir.push_str("declare double @llvm.pow.f64(double, double)\n");}
    // UTF-8 length counts Unicode scalar values, not bytes.
    ir.push_str("@.lisan_alloc_head = internal global ptr null\ndefine internal ptr @lisan_alloc(i64 %size) {\nentry:\n  %total = add i64 %size, 8\n  %raw = call ptr @malloc(i64 %total)\n  %is_null = icmp eq ptr %raw, null\n  br i1 %is_null, label %oom, label %ok\noom:\n  call void @exit(i32 1)\n  unreachable\nok:\n  %prev = load ptr, ptr @.lisan_alloc_head\n  store ptr %prev, ptr %raw\n  store ptr %raw, ptr @.lisan_alloc_head\n  %payload = getelementptr i8, ptr %raw, i64 8\n  ret ptr %payload\n}\ndefine internal void @lisan_free_all() {\nentry:\n  %start = load ptr, ptr @.lisan_alloc_head\n  br label %loop\nloop:\n  %cur = phi ptr [ %start, %entry ], [ %next, %body ]\n  %done = icmp eq ptr %cur, null\n  br i1 %done, label %exit, label %body\nbody:\n  %next = load ptr, ptr %cur\n  call void @free(ptr %cur)\n  br label %loop\nexit:\n  store ptr null, ptr @.lisan_alloc_head\n  ret void\n}\n"); ir.push_str("define i64 @lisan_utf8_len(ptr %str) {\nentry:\n  br label %loop\nloop:\n  %p = phi ptr [ %str, %entry ], [ %next, %body ]\n  %count = phi i64 [ 0, %entry ], [ %add, %body ]\n  %byte = load i8, ptr %p\n  %end = icmp eq i8 %byte, 0\n  br i1 %end, label %done, label %body\nbody:\n  %mask = and i8 %byte, -64\n  %continuation = icmp eq i8 %mask, -128\n  %increment = zext i1 %continuation to i64\n  %amount = sub i64 1, %increment\n  %add = add i64 %count, %amount\n  %next = getelementptr i8, ptr %p, i64 1\n  br label %loop\ndone:\n  ret i64 %count\n}\n");
    ir.push_str("define internal ptr @lisan_utf8_char(ptr %str, i64 %want) {\nentry:\n  br label %loop\nloop:\n  %p = phi ptr [ %str, %entry ], [ %next, %step ]\n  %idx = phi i64 [ 0, %entry ], [ %idx_next, %step ]\n  %byte = load i8, ptr %p\n  %end = icmp eq i8 %byte, 0\n  br i1 %end, label %empty, label %body\nbody:\n  %mask = and i8 %byte, -64\n  %cont = icmp eq i8 %mask, -128\n  %here = icmp eq i64 %idx, %want\n  %notcont = xor i1 %cont, true\n  %found = and i1 %here, %notcont\n  br i1 %found, label %emit, label %step\nstep:\n  %inc = select i1 %cont, i64 0, i64 1\n  %idx_next = add i64 %idx, %inc\n  %next = getelementptr i8, ptr %p, i64 1\n  br label %loop\nemit:\n  %b0 = zext i8 %byte to i32\n  %lt128 = icmp ult i32 %b0, 128\n  %m224 = and i32 %b0, 224\n  %is2 = icmp eq i32 %m224, 192\n  %m240 = and i32 %b0, 240\n  %is3 = icmp eq i32 %m240, 224\n  %n3 = select i1 %is3, i64 3, i64 4\n  %n2 = select i1 %is2, i64 2, i64 %n3\n  %nlen = select i1 %lt128, i64 1, i64 %n2\n  %size = add i64 %nlen, 1\n  %buf = call ptr @lisan_alloc(i64 %size)\n  %copied = call ptr @memcpy(ptr %buf, ptr %p, i64 %nlen)\n  %tailp = getelementptr i8, ptr %buf, i64 %nlen\n  store i8 0, ptr %tailp\n  ret ptr %buf\nempty:\n  %e = call ptr @lisan_alloc(i64 1)\n  store i8 0, ptr %e\n  ret ptr %e\n}\n");
    ir.push_str("define internal i64 @lisan_utf8_offset(ptr %str, i64 %want) {\nentry:\n  br label %loop\nloop:\n  %p = phi ptr [ %str, %entry ], [ %next, %step ]\n  %idx = phi i64 [ 0, %entry ], [ %idx_next, %step ]\n  %byte = load i8, ptr %p\n  %end = icmp eq i8 %byte, 0\n  br i1 %end, label %done, label %body\nbody:\n  %mask = and i8 %byte, -64\n  %cont = icmp eq i8 %mask, -128\n  %here = icmp eq i64 %idx, %want\n  %notcont = xor i1 %cont, true\n  %found = and i1 %here, %notcont\n  br i1 %found, label %hit, label %step\nstep:\n  %inc = select i1 %cont, i64 0, i64 1\n  %idx_next = add i64 %idx, %inc\n  %next = getelementptr i8, ptr %p, i64 1\n  br label %loop\nhit:\n  %off = ptrtoint ptr %p to i64\n  %base = ptrtoint ptr %str to i64\n  %delta = sub i64 %off, %base\n  ret i64 %delta\ndone:\n  %len = call i64 @strlen(ptr %str)\n  ret i64 %len\n}\n");
    let nn = {let mut b="خطأ: القيمة في القاموس ليست رقمًا".as_bytes().to_vec(); b.push(0); b};
    let mk = {let mut b="خطأ: المفتاح غير موجود في القاموس".as_bytes().to_vec(); b.push(0); b};
    ir.push_str(&format!("%value = type {{ i64, double, ptr }}\n%map = type {{ i64, ptr, ptr }}\n@.not_number_text = private unnamed_addr constant [{} x i8] c\"{}\"\n@.missing_key_text = private unnamed_addr constant [{} x i8] c\"{}\"\n", nn.len(), escape_llvm(&nn), mk.len(), escape_llvm(&mk)));
    ir.push_str("define internal ptr @lisan_value_num_new(double %n) {\nentry:\n  %v = call ptr @lisan_alloc(i64 24)\n  %tp = getelementptr %value, ptr %v, i32 0, i32 0\n  store i64 1, ptr %tp\n  %np = getelementptr %value, ptr %v, i32 0, i32 1\n  store double %n, ptr %np\n  %pp = getelementptr %value, ptr %v, i32 0, i32 2\n  store ptr null, ptr %pp\n  ret ptr %v\n}\n");
    ir.push_str("define internal ptr @lisan_value_text_new(ptr %s) {\nentry:\n  %v = call ptr @lisan_alloc(i64 24)\n  %tp = getelementptr %value, ptr %v, i32 0, i32 0\n  store i64 2, ptr %tp\n  %np = getelementptr %value, ptr %v, i32 0, i32 1\n  store double 0.0, ptr %np\n  %pp = getelementptr %value, ptr %v, i32 0, i32 2\n  store ptr %s, ptr %pp\n  ret ptr %v\n}\n");
    ir.push_str("declare void @qsort(ptr, i64, i64, ptr)\ndefine internal i32 @lisan_cmp_double(ptr %a, ptr %b) {\nentry:\n  %x = load double, ptr %a\n  %y = load double, ptr %b\n  %lt = fcmp olt double %x, %y\n  %gt = fcmp ogt double %x, %y\n  %lo = select i1 %lt, i32 -1, i32 0\n  %r = select i1 %gt, i32 1, i32 %lo\n  ret i32 %r\n}\ndefine internal ptr @lisan_sorted_copy(ptr %data, i64 %len) {\nentry:\n  %bytes = mul i64 %len, 8\n  %buf = call ptr @lisan_alloc(i64 %bytes)\n  %n = icmp eq i64 %len, 0\n  br i1 %n, label %done, label %sort\nsort:\n  %cp = call ptr @memcpy(ptr %buf, ptr %data, i64 %bytes)\n  call void @qsort(ptr %buf, i64 %len, i64 8, ptr @lisan_cmp_double)\n  ret ptr %buf\ndone:\n  ret ptr %buf\n}\n");
    ir.push_str("define internal double @lisan_value_as_num(ptr %v) {\nentry:\n  %tp = getelementptr %value, ptr %v, i32 0, i32 0\n  %tag = load i64, ptr %tp\n  %isnum = icmp eq i64 %tag, 1\n  br i1 %isnum, label %ok, label %bad\nok:\n  %np = getelementptr %value, ptr %v, i32 0, i32 1\n  %n = load double, ptr %np\n  ret double %n\nbad:\n  call i32 @puts(ptr @.not_number_text)\n  call void @exit(i32 1)\n  unreachable\n}\n");
    ir.push_str("define internal ptr @lisan_value_as_text(ptr %v) {\nentry:\n  %tp = getelementptr %value, ptr %v, i32 0, i32 0\n  %tag = load i64, ptr %tp\n  %istext = icmp eq i64 %tag, 2\n  br i1 %istext, label %txt, label %num\ntxt:\n  %pp = getelementptr %value, ptr %v, i32 0, i32 2\n  %s = load ptr, ptr %pp\n  ret ptr %s\nnum:\n  %isnum = icmp eq i64 %tag, 1\n  br i1 %isnum, label %fmt, label %empty\nfmt:\n  %np = getelementptr %value, ptr %v, i32 0, i32 1\n  %n = load double, ptr %np\n  %buf = call ptr @lisan_alloc(i64 64)\n  call i32 (ptr, i64, ptr, ...) @snprintf(ptr %buf, i64 64, ptr @.number_text_format, double %n)\n  ret ptr %buf\nempty:\n  %e = call ptr @lisan_alloc(i64 1)\n  store i8 0, ptr %e\n  ret ptr %e\n}\n");
    ir.push_str("define internal ptr @lisan_value_list_new(ptr %s, i64 %tag) {\nentry:\n  %v = call ptr @lisan_alloc(i64 24)\n  %tp = getelementptr %value, ptr %v, i32 0, i32 0\n  store i64 %tag, ptr %tp\n  %np = getelementptr %value, ptr %v, i32 0, i32 1\n  store double 0.0, ptr %np\n  %pp = getelementptr %value, ptr %v, i32 0, i32 2\n  store ptr %s, ptr %pp\n  ret ptr %v\n}\ndefine internal i64 @lisan_value_as_list_len(ptr %v) {\nentry:\n  %pp = getelementptr %value, ptr %v, i32 0, i32 2\n  %s = load ptr, ptr %pp\n  %lp = getelementptr { i64, ptr }, ptr %s, i32 0, i32 0\n  %len = load i64, ptr %lp\n  ret i64 %len\n}\ndefine internal ptr @lisan_value_as_list_data(ptr %v) {\nentry:\n  %pp = getelementptr %value, ptr %v, i32 0, i32 2\n  %s = load ptr, ptr %pp\n  %dp = getelementptr { i64, ptr }, ptr %s, i32 0, i32 1\n  %d = load ptr, ptr %dp\n  ret ptr %d\n}\n");
    ir.push_str("define internal ptr @lisan_value_display(ptr %v) {\nentry:\n  %tp = getelementptr %value, ptr %v, i32 0, i32 0\n  %tag = load i64, ptr %tp\n  %istext = icmp eq i64 %tag, 2\n  br i1 %istext, label %q, label %raw\nq:\n  %pp = getelementptr %value, ptr %v, i32 0, i32 2\n  %s = load ptr, ptr %pp\n  %len = call i64 @strlen(ptr %s)\n  %room = add i64 %len, 3\n  %buf = call ptr @lisan_alloc(i64 %room)\n  store i8 39, ptr %buf\n  %dst = getelementptr i8, ptr %buf, i64 1\n  %cp = call ptr @memcpy(ptr %dst, ptr %s, i64 %len)\n  %coff = add i64 %len, 1\n  %cp2 = getelementptr i8, ptr %buf, i64 %coff\n  store i8 39, ptr %cp2\n  %eoff = add i64 %len, 2\n  %ep = getelementptr i8, ptr %buf, i64 %eoff\n  store i8 0, ptr %ep\n  ret ptr %buf\nraw:\n  %t = call ptr @lisan_value_as_text(ptr %v)\n  ret ptr %t\n}\n");
    ir.push_str("define internal ptr @lisan_value_json(ptr %v) {\nentry:\n  %tp = getelementptr %value, ptr %v, i32 0, i32 0\n  %tag = load i64, ptr %tp\n  %istext = icmp eq i64 %tag, 2\n  br i1 %istext, label %txt, label %num\ntxt:\n  %pp = getelementptr %value, ptr %v, i32 0, i32 2\n  %s = load ptr, ptr %pp\n  %len = call i64 @strlen(ptr %s)\n  %room = add i64 %len, 3\n  %buf = call ptr @lisan_alloc(i64 %room)\n  store i8 34, ptr %buf\n  %dst = getelementptr i8, ptr %buf, i64 1\n  %copied = call ptr @memcpy(ptr %dst, ptr %s, i64 %len)\n  %closeoff = add i64 %len, 1\n  %closep = getelementptr i8, ptr %buf, i64 %closeoff\n  store i8 34, ptr %closep\n  %endoff = add i64 %len, 2\n  %endp = getelementptr i8, ptr %buf, i64 %endoff\n  store i8 0, ptr %endp\n  ret ptr %buf\nnum:\n  %isnum = icmp eq i64 %tag, 1\n  br i1 %isnum, label %fmt, label %nul\nfmt:\n  %np = getelementptr %value, ptr %v, i32 0, i32 1\n  %n = load double, ptr %np\n  %nbuf = call ptr @lisan_alloc(i64 64)\n  call i32 (ptr, i64, ptr, ...) @snprintf(ptr %nbuf, i64 64, ptr @.number_text_format, double %n)\n  ret ptr %nbuf\nnul:\n  %nb = call ptr @lisan_alloc(i64 5)\n  store i8 110, ptr %nb\n  %n1 = getelementptr i8, ptr %nb, i64 1\n  store i8 117, ptr %n1\n  %n2 = getelementptr i8, ptr %nb, i64 2\n  store i8 108, ptr %n2\n  %n3 = getelementptr i8, ptr %nb, i64 3\n  store i8 108, ptr %n3\n  %n4 = getelementptr i8, ptr %nb, i64 4\n  store i8 0, ptr %n4\n  ret ptr %nb\n}\n");
    ir.push_str("define internal ptr @lisan_num_text(double %v) {\nentry:\n  %buf = call ptr @lisan_alloc(i64 64)\n  call i32 (ptr, i64, ptr, ...) @snprintf(ptr %buf, i64 64, ptr @.num_fmt15, double %v)\n  %r15 = call double @strtod(ptr %buf, ptr null)\n  %ok15 = fcmp oeq double %r15, %v\n  br i1 %ok15, label %done, label %try16\ntry16:\n  call i32 (ptr, i64, ptr, ...) @snprintf(ptr %buf, i64 64, ptr @.num_fmt16, double %v)\n  %r16 = call double @strtod(ptr %buf, ptr null)\n  %ok16 = fcmp oeq double %r16, %v\n  br i1 %ok16, label %done, label %try17\ntry17:\n  call i32 (ptr, i64, ptr, ...) @snprintf(ptr %buf, i64 64, ptr @.num_fmt17, double %v)\n  br label %done\ndone:\n  ret ptr %buf\n}\n");
    for fmt in ["%.15g","%.16g","%.17g"] {
        let mut bytes=fmt.as_bytes().to_vec();bytes.push(0);
        let sym=format!("@.num_fmt{}",fmt[2..4].to_string());
        ir.push_str(&format!("{} = private constant [{} x i8] c\"{}\"\n",sym,bytes.len(),escape_llvm(&bytes)));
    }
    let text_fmt=b"%.15g\0";
    ir.push_str(&format!("@.number_text_format = private constant [{} x i8] c\"{}\"\n",text_fmt.len(),escape_llvm(text_fmt)));
    let number_fmt=b"%.15g\n\0";
    ir.push_str(&format!("@.number_format = private unnamed_addr constant [{} x i8] c\"{}\"\n",number_fmt.len(),escape_llvm(number_fmt)));
    ir.push_str("@.json_true = private unnamed_addr constant [5 x i8] c\"true\\00\"\n@.json_false = private unnamed_addr constant [6 x i8] c\"false\\00\"\n");
    for (sym,value) in [('.'.to_string()+"true_text","صحيح"),('.'.to_string()+"false_text","خطأ")] {
        let mut bytes=value.as_bytes().to_vec();bytes.push(0);
        ir.push_str(&format!("@{} = private unnamed_addr constant [{} x i8] c\"{}\"\n",sym,bytes.len(),escape_llvm(&bytes)));
    }
    for (sym,bytes) in &module.strings {
        ir.push_str(&format!("@{} = private unnamed_addr constant [{} x i8] c\"{}\"\n",sym,bytes.len(),escape_llvm(bytes)));
    }
    for def in &module.type_defs { ir.push_str(def); ir.push('\n'); }
    ir.push('\n'); for function in &module.emitted_functions { ir.push_str(function); ir.push_str("\n\n"); } ir.push_str(&main_fn); ir.push('\n'); Ok(ir)
}
fn escape_llvm(bytes:&[u8])->String {
    bytes.iter().map(|b|if (32..=126).contains(b)&&*b!=b'"'&&*b!=b'\\'{(*b as char).to_string()} else {format!("\\{:02X}",b)}).collect()
}

pub fn emit_file(path:&Path)->Result<String,String>{
    let ast=crate::modules::load_file(path)?;
    generate_llvm(&ast)
}
pub fn normalize_executable_path(output: &Path) -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        if output.extension().is_none() {
            let mut with_ext = output.as_os_str().to_os_string();
            with_ext.push(".exe");
            return PathBuf::from(with_ext);
        }
    }
    output.to_path_buf()
}

pub fn resolve_c_compiler() -> String {
    std::env::var("CC")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "clang".to_string())
}

/// Compiles a Lisan file to a genuine native executable, without a VM or bundled interpreter.
/// Clang is used as the LLVM assembler/code generator and system linker.
pub fn build_native(source:&Path,output:&Path)->Result<PathBuf,String>{
    let ir=emit_file(source)?;
    let normalized = normalize_executable_path(output);
    let destination = if normalized.is_absolute() { normalized } else { std::env::current_dir().map_err(|e| e.to_string())?.join(normalized) };
    let parent=destination.parent().ok_or("مسار الناتج غير صالح")?;
    fs::create_dir_all(parent).map_err(|e|format!("تعذر إعداد مجلد الناتج: {}",e))?;
    let temporary=parent.join(format!(".lisan-ir-{}-{}.ll",std::process::id(),destination.file_name().unwrap().to_string_lossy()));
     fs::write(&temporary,ir).map_err(|e|format!("تعذر كتابة LLVM IR: {}",e))?;
       let compiler = resolve_c_compiler();
    let mut cmd = Command::new(&compiler);
    cmd.arg("-x").arg("ir").arg(&temporary).arg("-O2").arg("-o").arg(&destination);
    #[cfg(not(target_os = "windows"))]
    cmd.arg("-lm");
    let command = cmd.output();
    let _=fs::remove_file(&temporary);
    let result=command.map_err(|e|format!("تعذر تشغيل Clang؛ ثبّت clang وأضفه إلى PATH: {}",e))?;
    if !result.status.success(){return Err(format!("فشلت الترجمة الأصلية: {}",String::from_utf8_lossy(&result.stderr)));}
    Ok(destination)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn translate(source:&str)->Result<String,String>{generate_llvm(&crate::parser::parse(crate::lexer::tokenize(source)? )?)}
    #[test] fn real_machine_ir(){let ir=translate("ليكن س = 3؛ اطبع(س ** 2)؛").unwrap();assert!(ir.contains("define i32 @main"));assert!(ir.contains("llvm.pow.f64"));assert!(!ir.contains("Interpreter"));}
    #[test] fn dynamic_features_rejected(){assert!(translate("حاول { اطبع(1) }").is_err());}
    #[test] fn types_checked(){let e=translate("ليكن س = 2؛ س = صحيح؛").unwrap_err();assert!(e.contains("الإسناد"));}
    #[test] fn short_circuit_ir(){let ir=translate("اطبع(صحيح و خطأ)؛").unwrap();assert!(ir.contains("phi i1"));}
}
