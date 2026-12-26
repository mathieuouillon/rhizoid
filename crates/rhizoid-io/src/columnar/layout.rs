//! [`Interpretation`]: how a column is stored, which says what it reads as.

use core::fmt;

use super::{FieldType, Scalar, scalar_name};

/// How the values of a branch or a field are laid out.
#[derive(Clone, Debug, PartialEq)]
pub enum Interpretation {
    /// One value per entry.
    Primitive(Scalar),
    /// `len` values per entry (`x[3]/F`).
    FixedArray {
        /// The value type.
        scalar: Scalar,
        /// Values per entry.
        len: usize,
    },
    /// A variable number of values per entry (`x[n]/F`), each made of
    /// `inner` values (`x[n][3]/F` has `inner = 3`).
    Jagged {
        /// The value type.
        scalar: Scalar,
        /// Values per element.
        inner: usize,
    },
    /// One string per entry (`TLeafC`, `TString`, `std::string`).
    Strings,
    /// One value per entry, decoded from the class description in the file:
    /// whole objects, and collections that are not flat (`vector<string>`,
    /// nested vectors, sets, maps).
    Objects {
        /// What each entry holds: a C++ type (`TLorentzVector`), or one of
        /// each item of a collection (`TLorentzVector of each item`).
        class: String,
    },
}

impl Interpretation {
    /// The type of a field laid out so: of objects, any.
    pub(crate) fn field_type(&self) -> FieldType {
        let scalar = |s: &Scalar| Box::new(FieldType::Scalar(*s));
        match self {
            Self::Primitive(s) => FieldType::Scalar(*s),
            Self::FixedArray { scalar: s, len } => FieldType::Array {
                len: *len,
                item: scalar(s),
            },
            Self::Jagged {
                scalar: s,
                inner: 1,
            } => FieldType::Vec(scalar(s)),
            Self::Jagged { scalar: s, inner } => FieldType::Vec(Box::new(FieldType::Array {
                len: *inner,
                item: scalar(s),
            })),
            Self::Strings => FieldType::String,
            Self::Objects { .. } => FieldType::Any,
        }
    }
}

impl fmt::Display for Interpretation {
    /// As a Rust type: `f32`, `[f32; 3]`, `Vec<f32>`, `String`; and
    /// `Vec<f32> (×3)` for lists of `[f32; 3]`, which read flat.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Primitive(s) => f.write_str(scalar_name(*s)),
            Self::FixedArray { scalar, len } => write!(f, "[{}; {len}]", scalar_name(*scalar)),
            Self::Jagged { scalar, inner: 1 } => write!(f, "Vec<{}>", scalar_name(*scalar)),
            Self::Jagged { scalar, inner } => {
                write!(f, "Vec<{}> (×{inner})", scalar_name(*scalar))
            }
            Self::Strings => f.write_str("String"),
            Self::Objects { class } => write!(f, "Value ({class})"),
        }
    }
}
