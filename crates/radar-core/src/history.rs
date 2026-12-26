use im::{HashMap, OrdMap, ordmap::DiffItem};
use serde::{Serialize, Serializer};
use std::{
    ops::{Index, IndexMut},
    sync::Arc,
};

pub(crate) fn item_type(item: &serde_json::Value) -> Option<&str> {
    Some(match item["type"].as_str()? {
        "orbit_media" => "radar_media",
        "orbit_file" => "radar_file",
        "orbit_skill" => "radar_skill",
        "orbit_project_instructions" => "radar_project_instructions",
        "orbit_skill_catalog" => "radar_skill_catalog",
        "orbit_clock" => "radar_clock",
        kind => kind,
    })
}

pub trait Record: Clone + PartialEq {
    fn id(&self) -> Option<&str> {
        None
    }
}
impl Record for serde_json::Value {}

#[derive(Clone, Debug)]
pub struct History<T: Record> {
    rows: OrdMap<usize, Arc<T>>,
    ids: HashMap<String, usize>,
}
impl<T: Record> PartialEq for History<T> {
    fn eq(&self, other: &Self) -> bool {
        self.rows == other.rows
    }
}
impl<T: Record> Default for History<T> {
    fn default() -> Self {
        Self {
            rows: OrdMap::new(),
            ids: HashMap::new(),
        }
    }
}
impl<T: Record> History<T> {
    pub fn len(&self) -> usize {
        self.rows.len()
    }
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }
    pub(crate) fn truncate(&mut self, len: usize) {
        while self.len() > len {
            let removed = self.len() - 1;
            let value = self.rows.remove(&removed).expect("contiguous history");
            if let Some(id) = value.id()
                && self.ids.get(id) == Some(&removed)
            {
                self.ids.remove(id);
                if let Some((earlier, _)) =
                    self.rows.iter().rev().find(|(_, row)| row.id() == Some(id))
                {
                    self.ids.insert(id.to_owned(), *earlier);
                }
            }
        }
    }
    pub fn starts_with(&self, prefix: &Self) -> bool {
        if self.len() < prefix.len() {
            return false;
        }
        prefix.rows.iter().all(|(i, expected)| {
            self.rows
                .get(i)
                .is_some_and(|actual| Arc::ptr_eq(actual, expected) || actual == expected)
        })
    }
    pub fn push(&mut self, value: T) {
        let index = self.len();
        if let Some(id) = value.id() {
            self.ids.insert(id.to_owned(), index);
        }
        self.rows.insert(index, Arc::new(value));
    }
    pub fn iter(&self) -> impl DoubleEndedIterator<Item = &T> + ExactSizeIterator {
        self.rows.values().map(Arc::as_ref)
    }
    pub fn range(&self, start: usize) -> impl Iterator<Item = &T> {
        self.rows.range(start..).map(|(_, v)| v.as_ref())
    }
    pub fn index_of(&self, id: &str) -> Option<usize> {
        self.ids.get(id).copied()
    }
    pub fn by_id(&self, id: &str) -> Option<&T> {
        self.index_of(id).map(|i| &self[i])
    }
    pub fn by_id_mut(&mut self, id: &str) -> Option<&mut T> {
        let index = self.index_of(id)?;
        Some(&mut self[index])
    }
    pub fn shared(&self, index: usize) -> Arc<T> {
        self.rows[&index].clone()
    }
    pub fn last_mut(&mut self) -> Option<&mut T> {
        self.len().checked_sub(1).map(|i| &mut self[i])
    }
    pub fn ptr_eq(&self, other: &Self) -> bool {
        self.rows.ptr_eq(&other.rows)
    }
    pub fn changes<'a>(&'a self, next: &'a Self) -> impl Iterator<Item = (usize, Option<&'a T>)> {
        self.rows.diff(&next.rows).map(|diff| match diff {
            DiffItem::Add(i, value)
            | DiffItem::Update {
                new: (i, value), ..
            } => (*i, Some(value.as_ref())),
            DiffItem::Remove(i, _) => (*i, None),
        })
    }
}
impl<T: Record> Index<usize> for History<T> {
    type Output = T;
    fn index(&self, i: usize) -> &T {
        &self.rows[&i]
    }
}
impl<T: Record> IndexMut<usize> for History<T> {
    fn index_mut(&mut self, i: usize) -> &mut T {
        Arc::make_mut(self.rows.get_mut(&i).expect("history index"))
    }
}
impl<T: Record> Extend<T> for History<T> {
    fn extend<I: IntoIterator<Item = T>>(&mut self, iter: I) {
        for value in iter {
            self.push(value);
        }
    }
}
impl<T: Record> FromIterator<T> for History<T> {
    fn from_iter<I: IntoIterator<Item = T>>(iter: I) -> Self {
        let mut rows = Self::default();
        rows.extend(iter);
        rows
    }
}
impl<T: Record> From<Vec<T>> for History<T> {
    fn from(values: Vec<T>) -> Self {
        values.into_iter().collect()
    }
}
impl<T: Record + Serialize> Serialize for History<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(self.iter())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Debug, PartialEq)]
    struct Item(&'static str, usize);
    impl Record for Item {
        fn id(&self) -> Option<&str> {
            Some(self.0)
        }
    }

    #[test]
    fn truncate_restores_earlier_duplicate_id_and_starts_with_checks_prefix() {
        let mut h = History::default();
        h.push(Item("dup", 1));
        let prefix = h.clone();
        h.push(Item("dup", 2));
        assert!(h.starts_with(&prefix));
        assert!(!prefix.starts_with(&h));
        let divergent = History::from(vec![Item("dup", 1), Item("dup", 3)]);
        assert!(!h.starts_with(&divergent));
        assert_eq!(h.index_of("dup"), Some(1));
        h.truncate(1);
        assert_eq!(h.index_of("dup"), Some(0));
        assert_eq!(h.by_id("dup"), Some(&Item("dup", 1)));
    }
}
