//! Compile-time hash of the wire schema.
//!
//! The walker folds a canonical encoding of every node of a root's
//! postcard-schema tree (type names, field and variant names, kind tags,
//! order) into a streaming [`Sha256`]. Nothing is buffered, so the cost is
//! linear in the tree. [`schema_hash!`](crate::schema_hash!) hashes each
//! root in a `const` block of its own, so no single evaluation walks every
//! tree, and folds the roots' digests in order. Nesting deeper than
//! [`MAX_DEPTH`] fails const evaluation and with it the build.
//! Self-referential types never get this far: their `SCHEMA` const refers to
//! itself and rustc rejects the cycle.
//!
//! ```compile_fail
//! #[derive(postcard_schema::Schema)]
//! struct Node {
//!     next: Option<Box<Node>>,
//! }
//! const HASH: [u8; 32] = core_schema::schema_hash!(Node);
//! ```
//!
//! Thirty-two levels of nesting are accepted:
//!
//! ```
//! type Deep = Option<Option<Option<Option<Option<Option<Option<Option<
//!     Option<Option<Option<Option<Option<Option<Option<Option<
//!     Option<Option<Option<Option<Option<Option<Option<Option<
//!     Option<Option<Option<Option<Option<Option<Option<Option<u8>>>>>>>>>>>>>>>>>>>>>>>>>>>>>>>>;
//! const HASH: [u8; 32] = core_schema::schema_hash!(Deep);
//! ```
//!
//! and thirty-three are not:
//!
//! ```compile_fail
//! type Deep = Option<Option<Option<Option<Option<Option<Option<Option<
//!     Option<Option<Option<Option<Option<Option<Option<Option<
//!     Option<Option<Option<Option<Option<Option<Option<Option<
//!     Option<Option<Option<Option<Option<Option<Option<Option<Option<u8>>>>>>>>>>>>>>>>>>>>>>>>>>>>>>>>>;
//! const HASH: [u8; 32] = core_schema::schema_hash!(Deep);
//! ```

use postcard_schema::schema::{
    DataModelType, DataModelVariant, NamedType, NamedValue, NamedVariant,
};

use crate::sha256::Sha256;

/// Deepest nesting a wire type may have.
pub const MAX_DEPTH: usize = 32;

/// Domain separation prefixes, so neither hash can collide with another
/// use of SHA-256 over similar bytes, nor with each other.
const ROOT_DOMAIN: &[u8] = b"cockpit/schema-root\0";
const DOMAIN: &[u8] = b"cockpit/schema-hash\0";

/// The schema hash of root types, in the order given:
/// `schema_hash!(A, B)` differs from `schema_hash!(B, A)`.
#[macro_export]
macro_rules! schema_hash {
    ($($root:ty),+ $(,)?) => {
        $crate::schema_hash::combine(&[$(
            const {
                $crate::schema_hash::hash_root(
                    <$root as $crate::schema_hash::Schema>::SCHEMA,
                )
            }
        ),+])
    };
}

#[doc(hidden)]
pub use postcard_schema::Schema;

/// Hashes one root type's tree: a digest for [`combine`].
#[must_use]
pub const fn hash_root(root: &NamedType) -> [u8; 32] {
    named_type(Sha256::new().update(ROOT_DOMAIN), root, 0).finalize()
}

/// Folds the digests of root types, in order, into a schema hash.
#[must_use]
pub const fn combine(digests: &[[u8; 32]]) -> [u8; 32] {
    let mut state = count(Sha256::new().update(DOMAIN), digests.len());
    let mut i = 0;
    while i < digests.len() {
        state = state.update(&digests[i]);
        i += 1;
    }
    state.finalize()
}

const fn count(state: Sha256, n: usize) -> Sha256 {
    assert!(n <= u32::MAX as usize, "schema node has too many children");
    #[expect(
        clippy::cast_possible_truncation,
        reason = "bounded by the assert above"
    )]
    state.update(&(n as u32).to_be_bytes())
}

const fn text(state: Sha256, s: &str) -> Sha256 {
    count(state, s.len()).update(s.as_bytes())
}

const fn tag(state: Sha256, t: u8) -> Sha256 {
    state.update(&[t])
}

const fn named_type(state: Sha256, ty: &NamedType, depth: usize) -> Sha256 {
    assert!(
        depth <= MAX_DEPTH,
        "wire type nesting exceeds MAX_DEPTH (32)"
    );
    data_model(text(state, ty.name), ty.ty, depth)
}

const fn named_types(mut state: Sha256, types: &[&NamedType], depth: usize) -> Sha256 {
    state = count(state, types.len());
    let mut i = 0;
    while i < types.len() {
        state = named_type(state, types[i], depth + 1);
        i += 1;
    }
    state
}

const fn named_values(mut state: Sha256, values: &[&NamedValue], depth: usize) -> Sha256 {
    state = count(state, values.len());
    let mut i = 0;
    while i < values.len() {
        state = named_type(text(state, values[i].name), values[i].ty, depth + 1);
        i += 1;
    }
    state
}

const fn named_variants(mut state: Sha256, variants: &[&NamedVariant], depth: usize) -> Sha256 {
    state = count(state, variants.len());
    let mut i = 0;
    while i < variants.len() {
        state = text(state, variants[i].name);
        state = match variants[i].ty {
            DataModelVariant::UnitVariant => tag(state, 0),
            DataModelVariant::NewtypeVariant(inner) => named_type(tag(state, 1), inner, depth + 1),
            DataModelVariant::TupleVariant(items) => named_types(tag(state, 2), items, depth),
            DataModelVariant::StructVariant(fields) => named_values(tag(state, 3), fields, depth),
        };
        i += 1;
    }
    state
}

/// Every kind gets a fixed tag; the numbering is part of the hash definition
/// and never changes.
const fn data_model(state: Sha256, ty: &DataModelType, depth: usize) -> Sha256 {
    match ty {
        DataModelType::Bool => tag(state, 1),
        DataModelType::I8 => tag(state, 2),
        DataModelType::U8 => tag(state, 3),
        DataModelType::I16 => tag(state, 4),
        DataModelType::I32 => tag(state, 5),
        DataModelType::I64 => tag(state, 6),
        DataModelType::I128 => tag(state, 7),
        DataModelType::U16 => tag(state, 8),
        DataModelType::U32 => tag(state, 9),
        DataModelType::U64 => tag(state, 10),
        DataModelType::U128 => tag(state, 11),
        DataModelType::Usize => tag(state, 12),
        DataModelType::Isize => tag(state, 13),
        DataModelType::F32 => tag(state, 14),
        DataModelType::F64 => tag(state, 15),
        DataModelType::Char => tag(state, 16),
        DataModelType::String => tag(state, 17),
        DataModelType::ByteArray => tag(state, 18),
        DataModelType::Option(inner) => named_type(tag(state, 19), inner, depth + 1),
        DataModelType::Unit => tag(state, 20),
        DataModelType::UnitStruct => tag(state, 21),
        DataModelType::NewtypeStruct(inner) => named_type(tag(state, 22), inner, depth + 1),
        DataModelType::Seq(inner) => named_type(tag(state, 23), inner, depth + 1),
        DataModelType::Tuple(items) => named_types(tag(state, 24), items, depth),
        DataModelType::TupleStruct(items) => named_types(tag(state, 25), items, depth),
        DataModelType::Map { key, val } => {
            named_type(named_type(tag(state, 26), key, depth + 1), val, depth + 1)
        }
        DataModelType::Struct(fields) => named_values(tag(state, 27), fields, depth),
        DataModelType::Enum(variants) => named_variants(tag(state, 28), variants, depth),
        DataModelType::Schema => tag(state, 29),
    }
}

#[cfg(test)]
mod tests {
    #![expect(dead_code, reason = "only the schemas are used")]

    // Every variant is named `T`, so only the field-level change differs.
    mod base {
        #[derive(postcard_schema::Schema)]
        pub(super) struct T {
            x: u32,
            y: String,
        }
    }
    mod renamed_field {
        #[derive(postcard_schema::Schema)]
        pub(super) struct T {
            x: u32,
            z: String,
        }
    }
    mod reordered {
        #[derive(postcard_schema::Schema)]
        pub(super) struct T {
            y: String,
            x: u32,
        }
    }
    mod retyped {
        #[derive(postcard_schema::Schema)]
        pub(super) struct T {
            x: u64,
            y: String,
        }
    }
    mod unit_to_newtype {
        #[derive(postcard_schema::Schema)]
        pub(super) enum T {
            A(u32),
        }
    }
    mod unit_variant {
        #[derive(postcard_schema::Schema)]
        pub(super) enum T {
            A,
        }
    }

    #[test]
    fn identical_definitions_hash_identically() {
        mod again {
            #[derive(postcard_schema::Schema)]
            pub(super) struct T {
                x: u32,
                y: String,
            }
        }
        assert_eq!(schema_hash!(base::T), schema_hash!(again::T));
    }

    #[test]
    fn every_kind_of_change_moves_the_hash() {
        let original = schema_hash!(base::T);
        for (what, changed) in [
            ("field renamed", schema_hash!(renamed_field::T)),
            ("fields reordered", schema_hash!(reordered::T)),
            ("field retyped", schema_hash!(retyped::T)),
        ] {
            assert_ne!(original, changed, "{what}");
        }
        assert_ne!(
            schema_hash!(unit_variant::T),
            schema_hash!(unit_to_newtype::T)
        );
        assert_ne!(
            schema_hash!(base::T, u8),
            schema_hash!(u8, base::T),
            "root order"
        );
        assert_ne!(original, schema_hash!(base::T, base::T), "root count");
    }
}
