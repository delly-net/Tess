//! Semantic type representation for the M1 checker.
//!
//! This is deliberately separate from `ast::TypeExpr`: `TypeExpr` is the
//! surface syntax, while `Ty` is the resolved, canonical form used by name
//! resolution, inference and unification.

use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IntTy {
    I8,
    I16,
    I32,
    I64,
    U8,
    U16,
    U32,
    U64,
}

impl IntTy {
    pub fn name(self) -> &'static str {
        match self {
            IntTy::I8 => "Int8",
            IntTy::I16 => "Int16",
            IntTy::I32 => "Int32",
            IntTy::I64 => "Int64",
            IntTy::U8 => "UInt8",
            IntTy::U16 => "UInt16",
            IntTy::U32 => "UInt32",
            IntTy::U64 => "UInt64",
        }
    }

    pub fn is_signed(self) -> bool {
        matches!(self, IntTy::I8 | IntTy::I16 | IntTy::I32 | IntTy::I64)
    }

    /// Maps a surface type name (`Int8`, `UInt64`, …) to an integer type.
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "Int8" => IntTy::I8,
            "Int16" => IntTy::I16,
            "Int32" => IntTy::I32,
            "Int64" => IntTy::I64,
            "UInt8" => IntTy::U8,
            "UInt16" => IntTy::U16,
            "UInt32" => IntTy::U32,
            "UInt64" => IntTy::U64,
            _ => return None,
        })
    }

    /// Maps a literal suffix (`u8`, `i64`, …) to an integer type.
    pub fn from_suffix(suffix: &str) -> Option<Self> {
        Some(match suffix {
            "i8" => IntTy::I8,
            "i16" => IntTy::I16,
            "i32" => IntTy::I32,
            "i64" => IntTy::I64,
            "u8" => IntTy::U8,
            "u16" => IntTy::U16,
            "u32" => IntTy::U32,
            "u64" => IntTy::U64,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FloatTy {
    F32,
    F64,
}

impl FloatTy {
    pub fn name(self) -> &'static str {
        match self {
            FloatTy::F32 => "Float32",
            FloatTy::F64 => "Float64",
        }
    }
}

/// A resolved Tess type.
#[derive(Debug, Clone, PartialEq)]
pub enum Ty {
    Unit,
    Bool,
    Char,
    String,
    Int(IntTy),
    Float(FloatTy),
    /// `[T]` — dynamically sized array.
    Array(Box<Ty>),
    /// `[T; N]` — fixed-size array.
    ArrayN(Box<Ty>, usize),
    /// `Option<T>` (`T?`).
    Option(Box<Ty>),
    /// `Result<T, E>`.
    Result(Box<Ty>, Box<Ty>),
    Ref {
        mutable: bool,
        inner: Box<Ty>,
    },
    Fn(Vec<Ty>, Box<Ty>),
    Struct(String, Vec<Ty>),
    Enum(String, Vec<Ty>),
    /// A rigid generic parameter, e.g. `T` inside `fn f<T>(...)`.
    Generic(String),
    /// An inference variable; resolved by the `Infer` table.
    Var(u32),
    /// Poison type produced after an error, to suppress cascades.
    Error,
}

impl Ty {
    pub fn int_default() -> Ty {
        Ty::Int(IntTy::I64)
    }

    pub fn float_default() -> Ty {
        Ty::Float(FloatTy::F64)
    }

    pub fn unit() -> Ty {
        Ty::Unit
    }

    pub fn is_integer(&self) -> bool {
        matches!(self, Ty::Int(_))
    }

    pub fn is_float(&self) -> bool {
        matches!(self, Ty::Float(_))
    }

    pub fn is_numeric(&self) -> bool {
        self.is_integer() || self.is_float()
    }

    pub fn is_error(&self) -> bool {
        matches!(self, Ty::Error)
    }

    pub fn is_plain_data(&self) -> bool {
        matches!(
            self,
            Ty::Bool
                | Ty::Char
                | Ty::String
                | Ty::Int(_)
                | Ty::Float(_)
                | Ty::Struct(_, _)
                | Ty::Enum(_, _)
        )
    }

    pub fn as_ref_inner(&self) -> Option<(&Ty, bool)> {
        match self {
            Ty::Ref { mutable, inner } => Some((inner.as_ref(), *mutable)),
            _ => None,
        }
    }

    /// Whether the type mentions a reference anywhere (used to reject `&T`
    /// outside function parameters, §5.3).
    pub fn contains_ref(&self) -> bool {
        match self {
            Ty::Ref { .. } => true,
            Ty::Array(inner) | Ty::ArrayN(inner, _) | Ty::Option(inner) => inner.contains_ref(),
            Ty::Result(a, b) => a.contains_ref() || b.contains_ref(),
            Ty::Fn(params, ret) => params.iter().any(Ty::contains_ref) || ret.contains_ref(),
            Ty::Struct(_, args) | Ty::Enum(_, args) => args.iter().any(Ty::contains_ref),
            _ => false,
        }
    }
}

impl fmt::Display for Ty {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Ty::Unit => f.write_str("Unit"),
            Ty::Bool => f.write_str("Bool"),
            Ty::Char => f.write_str("Char"),
            Ty::String => f.write_str("String"),
            Ty::Int(int) => f.write_str(int.name()),
            Ty::Float(float) => f.write_str(float.name()),
            Ty::Array(inner) => write!(f, "[{inner}]"),
            Ty::ArrayN(inner, len) => write!(f, "[{inner}; {len}]"),
            Ty::Option(inner) => write!(f, "{inner}?"),
            Ty::Result(ok, err) => write!(f, "Result<{ok}, {err}>"),
            Ty::Ref { mutable, inner } => {
                if *mutable {
                    write!(f, "&var {inner}")
                } else {
                    write!(f, "&{inner}")
                }
            }
            Ty::Fn(params, ret) => {
                let params = params
                    .iter()
                    .map(|p| p.to_string())
                    .collect::<Vec<_>>()
                    .join(", ");
                write!(f, "fn({params}) -> {ret}")
            }
            Ty::Struct(name, args) | Ty::Enum(name, args) => {
                f.write_str(name)?;
                if !args.is_empty() {
                    let args = args
                        .iter()
                        .map(|a| a.to_string())
                        .collect::<Vec<_>>()
                        .join(", ");
                    write!(f, "<{args}>")?;
                }
                Ok(())
            }
            Ty::Generic(name) => f.write_str(name),
            Ty::Var(id) => write!(f, "?{id}"),
            Ty::Error => f.write_str("<error>"),
        }
    }
}
