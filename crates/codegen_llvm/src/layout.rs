//! Sizes, alignments and field offsets of the values generated code
//! keeps, as LLVM lays out their types: `rain_mir::layout`, which lowering
//! also uses to refuse value types over 2 GiB (E0516).

pub use rain_mir::layout::*;
