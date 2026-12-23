//! A map keyed by ARN that holds each ARN once.

use crate::Arn;
use iddqd::id_ord_map::{self, IdOrdMap};
use iddqd::{IdOrdItem, id_upcast};
use std::iter::Map;

/// Something known by one ARN, which an [`ArnMap`] can hold.
pub trait HasArn {
    /// What the ARN names, for the error when it is given twice.
    const WHAT: &'static str;

    fn arn(&self) -> &Arn;
}

/// The same ARN was given twice where each may appear once.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{what} {arn} appears more than once")]
pub struct DuplicateArn {
    /// What the ARN names: a resource, or a placement.
    pub what: &'static str,
    pub arn: Arn,
}

/// Items keyed by ARN, in ARN order. An ARN is present once and is never
/// replaced, so nothing that walks the map can count an item twice.
#[derive(Debug, Clone)]
pub struct ArnMap<T: HasArn>(IdOrdMap<Entry<T>>);

/// An item as the map holds it. Named by the iterators but not exported.
#[derive(Debug, Clone)]
pub struct Entry<T>(T);

impl<T> Entry<T> {
    fn item(&self) -> &T {
        &self.0
    }

    fn into_item(self) -> T {
        self.0
    }
}

impl<T: HasArn> IdOrdItem for Entry<T> {
    type Key<'a>
        = &'a str
    where
        T: 'a;

    fn key(&self) -> Self::Key<'_> {
        self.0.arn().as_str()
    }

    id_upcast!();
}

impl<T: HasArn> ArnMap<T> {
    /// Key `items` by ARN, refusing an ARN that appears twice.
    pub fn unique(
        items: impl IntoIterator<Item = T>,
    ) -> Result<Self, DuplicateArn> {
        let mut map = Self::default();
        for item in items {
            map.insert(item)?;
        }
        Ok(map)
    }

    /// Add an item, refusing one whose ARN is already present.
    pub fn insert(&mut self, item: T) -> Result<(), DuplicateArn> {
        self.0.insert_unique(Entry(item)).map_err(|e| DuplicateArn {
            what: T::WHAT,
            arn: e.new_item().item().arn().clone(),
        })
    }

    pub fn get(&self, arn: &str) -> Option<&T> {
        self.0.get(arn).map(Entry::item)
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = &T> {
        self.into_iter()
    }
}

impl<T: HasArn> Default for ArnMap<T> {
    fn default() -> Self {
        Self(IdOrdMap::new())
    }
}

impl<'a, T: HasArn> IntoIterator for &'a ArnMap<T> {
    type Item = &'a T;
    type IntoIter =
        Map<id_ord_map::Iter<'a, Entry<T>>, fn(&'a Entry<T>) -> &'a T>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.iter().map(Entry::item)
    }
}

impl<T: HasArn> IntoIterator for ArnMap<T> {
    type Item = T;
    type IntoIter = Map<id_ord_map::IntoIter<Entry<T>>, fn(Entry<T>) -> T>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.into_iter().map(Entry::into_item)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, Clone, PartialEq)]
    struct Item(Arn, u8);

    impl HasArn for Item {
        const WHAT: &'static str = "item";

        fn arn(&self) -> &Arn {
            &self.0
        }
    }

    #[test]
    fn a_repeated_arn_is_refused_and_the_first_item_stays() {
        let mut map = ArnMap::unique([Item("b".into(), 1)]).unwrap();
        let err = map.insert(Item("b".into(), 2)).unwrap_err();
        assert_eq!(err.to_string(), "item b appears more than once");
        assert_eq!(map.get("b"), Some(&Item("b".into(), 1)));
        assert_eq!(map.get("a"), None);
    }

    #[test]
    fn items_come_back_in_arn_order_whatever_order_they_went_in() {
        let items = ["c", "a", "b"].map(|a| Item(a.into(), 0));
        let map = ArnMap::unique(items).unwrap();
        let arns: Vec<&str> = map.iter().map(|i| i.0.as_str()).collect();
        assert_eq!(arns, ["a", "b", "c"]);
        let owned: Vec<Arn> = map.into_iter().map(|i| i.0).collect();
        assert_eq!(owned, ["a", "b", "c"].map(Arn::from));
    }
}
