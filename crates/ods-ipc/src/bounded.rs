//! Serde helpers that enforce element caps *while* decoding.
//!
//! postcard encodes a sequence as `varint(len)` followed by the elements, and
//! serde's stock `Vec` impl preallocates from that untrusted length (capped at
//! 1 MiB per vector). These helpers instead reject a length above the cap
//! before allocating anything and preallocate at most [`PREALLOC_BYTES`], so
//! memory grows only with elements that are actually present in the frame.

use std::fmt;
use std::marker::PhantomData;

use serde::de::{self, Deserialize, Deserializer, SeqAccess, Visitor};

/// Upper bound for the up-front allocation of one decoded vector.
pub(crate) const PREALLOC_BYTES: usize = 16 * 1024;

/// Deserializes a `Vec<T>` holding at most `MAX` elements.
pub(crate) fn vec<'de, D, T, const MAX: usize>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    deserializer.deserialize_seq(BoundedVecVisitor::<T, MAX>(PhantomData))
}

struct BoundedVecVisitor<T, const MAX: usize>(PhantomData<T>);

impl<'de, T: Deserialize<'de>, const MAX: usize> Visitor<'de> for BoundedVecVisitor<T, MAX> {
    type Value = Vec<T>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "a sequence of at most {MAX} elements")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let announced = seq.size_hint().unwrap_or(0);
        if announced > MAX {
            return Err(de::Error::invalid_length(announced, &self));
        }
        let per_item = size_of::<T>().max(1);
        let mut out = Vec::with_capacity(announced.min(PREALLOC_BYTES / per_item));
        while let Some(item) = seq.next_element()? {
            if out.len() == MAX {
                return Err(de::Error::invalid_length(MAX + 1, &self));
            }
            out.push(item);
        }
        Ok(out)
    }
}
