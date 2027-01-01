//! Compiled Papyrus (.pex) for Skyrim: big-endian, version 3.x, from the publicly documented format
//! (port of papyrus/src/Pex.cpp; tools/re/pex.py is the matching Python reader).

use super::{from_bytes, lower};
use std::collections::BTreeMap;
use std::rc::Rc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    Nop, IAdd, FAdd, ISub, FSub, IMul, FMul, IDiv, FDiv, IMod, Not, INeg, FNeg, Assign, Cast,
    CmpEq, CmpLt, CmpLe, CmpGt, CmpGe, Jmp, JmpT, JmpF, CallMethod, CallParent, CallStatic, Return,
    StrCat, PropGet, PropSet, ArrayCreate, ArrayLength, ArrayGetElement, ArraySetElement,
    ArrayFindElement, ArrayRFindElement,
}

const OPS: [Op; 36] = [
    Op::Nop, Op::IAdd, Op::FAdd, Op::ISub, Op::FSub, Op::IMul, Op::FMul, Op::IDiv, Op::FDiv, Op::IMod, Op::Not, Op::INeg, Op::FNeg,
    Op::Assign, Op::Cast, Op::CmpEq, Op::CmpLt, Op::CmpLe, Op::CmpGt, Op::CmpGe, Op::Jmp, Op::JmpT, Op::JmpF, Op::CallMethod,
    Op::CallParent, Op::CallStatic, Op::Return, Op::StrCat, Op::PropGet, Op::PropSet, Op::ArrayCreate, Op::ArrayLength,
    Op::ArrayGetElement, Op::ArraySetElement, Op::ArrayFindElement, Op::ArrayRFindElement,
];

impl Op {
    /// (fixed operands, followed by a counted list of call arguments)
    pub fn shape(self) -> (usize, bool) {
        match self {
            Op::Nop => (0, false),
            Op::Jmp | Op::Return => (1, false),
            Op::Not | Op::INeg | Op::FNeg | Op::Assign | Op::Cast | Op::JmpT | Op::JmpF | Op::ArrayCreate | Op::ArrayLength => (2, false),
            Op::CallParent => (2, true),
            Op::CallMethod | Op::CallStatic => (3, true),
            Op::ArrayFindElement | Op::ArrayRFindElement => (4, false),
            _ => (3, false),
        }
    }
}

/// An instruction operand: an identifier (variable) or a literal.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Arg {
    #[default]
    None,
    Ident(String),
    Str(String),
    Int(i32),
    Float(f32),
    Bool(bool),
}

impl Arg {
    /// The identifier or string text ("" for other kinds), like the C++ `Arg::s`.
    pub fn s(&self) -> &str {
        match self {
            Arg::Ident(s) | Arg::Str(s) => s,
            _ => "",
        }
    }
    /// The integer (0 for other kinds), like the C++ `Arg::i`.
    pub fn i(&self) -> i32 {
        match self {
            Arg::Int(i) => *i,
            _ => 0,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Instruction {
    pub op: Op,
    pub args: Vec<Arg>, // fixed operands, then any call arguments
}

#[derive(Clone, Debug, Default)]
pub struct Function {
    pub name: String,
    pub return_type: String,
    pub is_global: bool,
    pub is_native: bool,
    pub params: Vec<(String, String)>, // (name, type)
    pub locals: Vec<(String, String)>,
    pub code: Vec<Instruction>,
}

#[derive(Clone, Debug, Default)]
pub struct Variable {
    pub name: String,
    pub ty: String,
    pub initial: Arg,
}

#[derive(Clone, Debug, Default)]
pub struct Property {
    pub name: String,
    pub ty: String,
    pub auto_var: String,
    pub is_auto: bool,
    pub getter: Option<Rc<Function>>,
    pub setter: Option<Rc<Function>>,
}

#[derive(Clone, Debug, Default)]
pub struct Script {
    pub name: String,
    pub parent: String,
    pub auto_state: String,
    pub variables: Vec<Variable>,
    pub properties: Vec<Property>,
    /// The object carries the "Conditional" user flag: its variables are visible to GetVMQuestVariable /
    /// GetVMScriptVariable (SkyrimVR.exe 0x1402E7700 visits only such scripts, docs/re/AI.md 9.4).
    pub conditional: bool,
    /// state (lower-case, "" = default) -> function (lower-case) -> function
    pub states: BTreeMap<String, BTreeMap<String, Rc<Function>>>,
}

struct Reader<'a> {
    b: &'a [u8],
    p: usize,
}

impl Reader<'_> {
    fn need(&self, n: usize) -> Result<(), String> {
        if self.p + n > self.b.len() {
            return Err("truncated .pex".into());
        }
        Ok(())
    }
    fn u8(&mut self) -> Result<u8, String> {
        self.need(1)?;
        self.p += 1;
        Ok(self.b[self.p - 1])
    }
    fn u16(&mut self) -> Result<u16, String> {
        self.need(2)?;
        self.p += 2;
        Ok(u16::from_be_bytes([self.b[self.p - 2], self.b[self.p - 1]]))
    }
    fn u32(&mut self) -> Result<u32, String> {
        self.need(4)?;
        self.p += 4;
        Ok(u32::from_be_bytes(self.b[self.p - 4..self.p].try_into().unwrap()))
    }
    fn u64(&mut self) -> Result<u64, String> {
        let hi = self.u32()? as u64;
        Ok(hi << 32 | self.u32()? as u64)
    }
    fn wstr(&mut self) -> Result<String, String> {
        let n = self.u16()? as usize;
        self.need(n)?;
        self.p += n;
        Ok(from_bytes(&self.b[self.p - n..self.p]))
    }
    fn skip(&mut self, n: usize) -> Result<(), String> {
        self.need(n)?;
        self.p += n;
        Ok(())
    }
}

struct Parser<'a> {
    r: Reader<'a>,
    strings: Vec<String>,
}

impl Parser<'_> {
    fn str(&mut self) -> Result<String, String> {
        let i = self.r.u16()? as usize;
        self.strings.get(i).cloned().ok_or_else(|| "string index out of range".to_string())
    }

    fn value(&mut self) -> Result<Arg, String> {
        Ok(match self.r.u8()? {
            0 => Arg::None,
            1 => Arg::Ident(self.str()?),
            2 => Arg::Str(self.str()?),
            3 => Arg::Int(self.r.u32()? as i32),
            4 => Arg::Float(f32::from_bits(self.r.u32()?)),
            5 => Arg::Bool(self.r.u8()? != 0),
            _ => return Err("bad operand type".into()),
        })
    }

    fn function(&mut self, name: String) -> Result<Function, String> {
        let mut f = Function { name, ..Default::default() };
        f.return_type = self.str()?;
        self.str()?;
        self.r.u32()?;
        let flags = self.r.u8()?;
        f.is_global = flags & 1 != 0;
        f.is_native = flags & 2 != 0;
        for _ in 0..self.r.u16()? {
            let n = self.str()?;
            f.params.push((n, self.str()?));
        }
        for _ in 0..self.r.u16()? {
            let n = self.str()?;
            f.locals.push((n, self.str()?));
        }
        for _ in 0..self.r.u16()? {
            let op = *OPS.get(self.r.u8()? as usize).ok_or_else(|| "bad opcode".to_string())?;
            let (fixed, varargs) = op.shape();
            let mut args = Vec::with_capacity(fixed);
            for _ in 0..fixed {
                args.push(self.value()?);
            }
            if varargs {
                let extra = self.value()?.i();
                for _ in 0..extra.max(0) {
                    args.push(self.value()?);
                }
            }
            f.code.push(Instruction { op, args });
        }
        Ok(f)
    }

    fn run(&mut self) -> Result<Script, String> {
        if self.r.u32()? != 0xFA57_C0DE {
            return Err("not a Skyrim .pex (bad magic)".into());
        }
        self.r.u8()?;
        self.r.u8()?;
        self.r.u16()?;
        self.r.u64()?;
        for _ in 0..3 {
            self.r.wstr()?; // source, user, machine
        }
        for _ in 0..self.r.u16()? {
            let s = self.r.wstr()?;
            self.strings.push(s);
        }
        if self.r.u8()? != 0 {
            // debug info
            self.r.u64()?;
            for _ in 0..self.r.u16()? {
                self.r.u16()?;
                self.r.u16()?;
                self.r.u16()?;
                self.r.u8()?;
                let n = self.r.u16()? as usize;
                self.r.skip(2 * n)?;
            }
        }
        let mut conditional_bit = None;
        for _ in 0..self.r.u16()? {
            // user flags: (name, bit index)
            let name = self.str()?;
            let bit = self.r.u8()?;
            if name.eq_ignore_ascii_case("conditional") {
                conditional_bit = Some(bit);
            }
        }
        if self.r.u16()? < 1 {
            return Err("no object in .pex".into());
        }
        let mut s = Script { name: self.str()?, ..Default::default() };
        self.r.u32()?; // object size
        s.parent = self.str()?;
        self.str()?; // doc
        let user_flags = self.r.u32()?;
        s.conditional = conditional_bit.is_some_and(|b| b < 32 && user_flags >> b & 1 != 0);
        s.auto_state = self.str()?;
        for _ in 0..self.r.u16()? {
            let name = self.str()?;
            let ty = self.str()?;
            self.r.u32()?;
            let initial = self.value()?;
            s.variables.push(Variable { name, ty, initial });
        }
        for _ in 0..self.r.u16()? {
            let mut p = Property { name: self.str()?, ty: self.str()?, ..Default::default() };
            self.str()?;
            self.r.u32()?;
            let flags = self.r.u8()?;
            if flags & 4 != 0 {
                p.is_auto = true;
                p.auto_var = self.str()?;
            } else {
                if flags & 1 != 0 {
                    p.getter = Some(Rc::new(self.function(format!("{}.get", p.name))?));
                }
                if flags & 2 != 0 {
                    p.setter = Some(Rc::new(self.function(format!("{}.set", p.name))?));
                }
            }
            s.properties.push(p);
        }
        for _ in 0..self.r.u16()? {
            let state = lower(&self.str()?);
            for _ in 0..self.r.u16()? {
                let name = self.str()?;
                let f = self.function(name.clone())?;
                s.states.entry(state.clone()).or_default().insert(lower(&name), Rc::new(f));
            }
            s.states.entry(state).or_default();
        }
        Ok(s)
    }
}

/// Parses a .pex; Err with the reason if it isn't a valid Skyrim script.
pub fn load(data: &[u8]) -> Result<Script, String> {
    Parser { r: Reader { b: data, p: 0 }, strings: Vec::new() }.run()
}

/// Writes scripts in the same binary format (tests assemble their own scripts, so no Bethesda data).
#[cfg(test)]
pub mod writer {
    use super::*;
    use crate::to_bytes;
    use std::collections::HashMap;

    pub fn id(s: &str) -> Arg {
        Arg::Ident(s.into())
    }
    pub fn st(s: &str) -> Arg {
        Arg::Str(s.into())
    }
    pub fn i(v: i32) -> Arg {
        Arg::Int(v)
    }
    pub fn f(v: f32) -> Arg {
        Arg::Float(v)
    }
    pub fn b(v: bool) -> Arg {
        Arg::Bool(v)
    }
    pub fn n() -> Arg {
        Arg::None
    }
    pub fn ins(op: Op, args: Vec<Arg>) -> Instruction {
        Instruction { op, args }
    }

    #[derive(Default)]
    pub struct PexWriter {
        out: Vec<u8>,
        strings: Vec<String>,
        index: HashMap<String, u16>,
    }

    impl PexWriter {
        pub fn write(&mut self, s: &Script) -> Vec<u8> {
            self.out.clear();
            self.strings.clear();
            self.index.clear();
            self.collect(s);
            self.u32(0xFA57_C0DE);
            self.u8(3);
            self.u8(2);
            self.u16(1);
            self.u32(0);
            self.u32(0);
            self.wstr(&format!("{}.psc", s.name));
            self.wstr("test");
            self.wstr("test");
            self.u16(self.strings.len() as u16);
            for k in 0..self.strings.len() {
                let t = self.strings[k].clone();
                self.wstr(&t);
            }
            self.u8(0); // no debug info
            if s.conditional {
                // one user flag, "conditional" at bit 1 (the compiler's table), set on the object
                self.u16(1);
                self.str("conditional");
                self.u8(1);
            } else {
                self.u16(0); // no user flags
            }
            self.u16(1); // one object
            self.str(&s.name);
            self.u32(0);
            self.str(&s.parent);
            self.str("");
            self.u32(if s.conditional { 1 << 1 } else { 0 });
            self.str(&s.auto_state);
            self.u16(s.variables.len() as u16);
            for v in &s.variables {
                self.str(&v.name);
                self.str(&v.ty);
                self.u32(0);
                self.val(&v.initial);
            }
            self.u16(s.properties.len() as u16);
            for p in &s.properties {
                self.str(&p.name);
                self.str(&p.ty);
                self.str("");
                self.u32(0);
                self.u8(if p.is_auto { 4 } else { (p.getter.is_some() as u8) | (p.setter.is_some() as u8) << 1 });
                if p.is_auto {
                    self.str(&p.auto_var);
                } else {
                    if let Some(g) = &p.getter {
                        self.func(g);
                    }
                    if let Some(g) = &p.setter {
                        self.func(g);
                    }
                }
            }
            self.u16(s.states.len() as u16);
            for (state, fns) in &s.states {
                self.str(state);
                self.u16(fns.len() as u16);
                for f in fns.values() {
                    self.str(&f.name);
                    self.func(f);
                }
            }
            std::mem::take(&mut self.out)
        }

        fn add(&mut self, s: &str) {
            if !self.index.contains_key(s) {
                self.index.insert(s.to_string(), self.strings.len() as u16);
                self.strings.push(s.to_string());
            }
        }
        fn collect_fn(&mut self, f: &Function) {
            self.add(&f.name);
            self.add(&f.return_type);
            self.add("");
            for (n, t) in f.params.iter().chain(f.locals.iter()) {
                self.add(n);
                self.add(t);
            }
            for i in &f.code {
                for a in &i.args {
                    if let Arg::Ident(s) | Arg::Str(s) = a {
                        self.add(s);
                    }
                }
            }
        }
        fn collect(&mut self, s: &Script) {
            if s.conditional {
                self.add("conditional");
            }
            self.add(&s.name);
            self.add(&s.parent);
            self.add("");
            self.add(&s.auto_state);
            for v in &s.variables {
                self.add(&v.name);
                self.add(&v.ty);
                if let Arg::Str(t) = &v.initial {
                    self.add(t);
                }
            }
            for p in &s.properties {
                self.add(&p.name);
                self.add(&p.ty);
                self.add(&p.auto_var);
                if let Some(g) = &p.getter {
                    self.collect_fn(g);
                }
                if let Some(g) = &p.setter {
                    self.collect_fn(g);
                }
            }
            for (st, fns) in &s.states {
                self.add(st);
                for f in fns.values() {
                    self.collect_fn(f);
                }
            }
        }
        fn func(&mut self, f: &Function) {
            self.str(&f.return_type);
            self.str("");
            self.u32(0);
            self.u8((f.is_global as u8) | (f.is_native as u8) << 1);
            self.u16(f.params.len() as u16);
            for (n, t) in &f.params {
                self.str(n);
                self.str(t);
            }
            self.u16(f.locals.len() as u16);
            for (n, t) in &f.locals {
                self.str(n);
                self.str(t);
            }
            self.u16(f.code.len() as u16);
            for i in &f.code {
                self.u8(OPS.iter().position(|o| *o == i.op).unwrap() as u8);
                let (fixed, varargs) = i.op.shape();
                for a in i.args.iter().take(fixed) {
                    self.val(a);
                }
                if varargs {
                    self.val(&Arg::Int((i.args.len() - fixed) as i32));
                    for a in i.args.iter().skip(fixed) {
                        self.val(a);
                    }
                }
            }
        }
        fn val(&mut self, a: &Arg) {
            match a {
                Arg::None => self.u8(0),
                Arg::Ident(s) => {
                    self.u8(1);
                    self.str(s)
                }
                Arg::Str(s) => {
                    self.u8(2);
                    self.str(s)
                }
                Arg::Int(v) => {
                    self.u8(3);
                    self.u32(*v as u32)
                }
                Arg::Float(v) => {
                    self.u8(4);
                    self.u32(v.to_bits())
                }
                Arg::Bool(v) => {
                    self.u8(5);
                    self.u8(*v as u8)
                }
            }
        }
        fn str(&mut self, s: &str) {
            let i = self.index[s];
            self.u16(i);
        }
        fn wstr(&mut self, s: &str) {
            let b = to_bytes(s);
            self.u16(b.len() as u16);
            self.out.extend_from_slice(&b);
        }
        fn u8(&mut self, v: u8) {
            self.out.push(v);
        }
        fn u16(&mut self, v: u16) {
            self.out.extend_from_slice(&v.to_be_bytes());
        }
        fn u32(&mut self, v: u32) {
            self.out.extend_from_slice(&v.to_be_bytes());
        }
    }
}
