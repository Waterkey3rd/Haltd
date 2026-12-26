//! Small zero-dependency O(1) LRU cache bounded by both total byte weight and entry count.

use std::collections::HashMap;
use std::hash::Hash;

struct Entry<K, V> {
    key: K,
    value: V,
    weight: usize,
    prev: Option<usize>,
    next: Option<usize>,
}

/// Fixed-budget LRU cache using an index-linked list over a `Vec` slab (no `unsafe`).
pub(crate) struct ByteLru<K, V> {
    max_bytes: usize,
    max_entries: usize,
    bytes: usize,
    map: HashMap<K, usize>,
    slots: Vec<Option<Entry<K, V>>>,
    free: Vec<usize>,
    head: Option<usize>,
    tail: Option<usize>,
}

impl<K: Eq + Hash + Clone, V> ByteLru<K, V> {
    pub(crate) fn new(max_bytes: usize, max_entries: usize) -> Self {
        Self {
            max_bytes: max_bytes.max(1),
            max_entries: max_entries.max(1),
            bytes: 0,
            map: HashMap::new(),
            slots: Vec::new(),
            free: Vec::new(),
            head: None,
            tail: None,
        }
    }

    pub(crate) fn bytes(&self) -> usize {
        self.bytes
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.map.len()
    }

    pub(crate) fn get(&mut self, key: &K) -> Option<&V> {
        let idx = *self.map.get(key)?;
        self.move_to_front(idx);
        self.slots[idx].as_ref().map(|e| &e.value)
    }

    pub(crate) fn insert(&mut self, key: K, value: V, weight: usize) {
        let weight = weight.max(1);
        if let Some(&idx) = self.map.get(&key) {
            if let Some(entry) = self.slots[idx].as_mut() {
                self.bytes = self.bytes.saturating_sub(entry.weight) + weight;
                entry.value = value;
                entry.weight = weight;
            }
            self.move_to_front(idx);
            self.evict_excess();
            return;
        }

        while (self.bytes + weight > self.max_bytes || self.map.len() >= self.max_entries)
            && self.tail.is_some()
        {
            self.evict_tail();
        }

        let idx = match self.free.pop() {
            Some(slot) => {
                self.slots[slot] = Some(Entry {
                    key: key.clone(),
                    value,
                    weight,
                    prev: None,
                    next: None,
                });
                slot
            }
            None => {
                let slot = self.slots.len();
                self.slots.push(Some(Entry {
                    key: key.clone(),
                    value,
                    weight,
                    prev: None,
                    next: None,
                }));
                slot
            }
        };
        self.map.insert(key, idx);
        self.bytes += weight;
        self.push_front(idx);
        self.evict_excess();
    }

    fn evict_excess(&mut self) {
        while (self.bytes > self.max_bytes || self.map.len() > self.max_entries)
            && self.map.len() > 1
        {
            self.evict_tail();
        }
    }

    fn push_front(&mut self, idx: usize) {
        let old_head = self.head;
        if let Some(entry) = self.slots[idx].as_mut() {
            entry.prev = None;
            entry.next = old_head;
        }
        if let Some(h) = old_head {
            if let Some(h_entry) = self.slots[h].as_mut() {
                h_entry.prev = Some(idx);
            }
        } else {
            self.tail = Some(idx);
        }
        self.head = Some(idx);
    }

    fn detach(&mut self, idx: usize) {
        let (prev, next) = match self.slots[idx].as_ref() {
            Some(e) => (e.prev, e.next),
            None => return,
        };
        if let Some(p) = prev {
            if let Some(pe) = self.slots[p].as_mut() {
                pe.next = next;
            }
        } else {
            self.head = next;
        }
        if let Some(n) = next {
            if let Some(ne) = self.slots[n].as_mut() {
                ne.prev = prev;
            }
        } else {
            self.tail = prev;
        }
        if let Some(e) = self.slots[idx].as_mut() {
            e.prev = None;
            e.next = None;
        }
    }

    fn move_to_front(&mut self, idx: usize) {
        if self.head == Some(idx) {
            return;
        }
        self.detach(idx);
        self.push_front(idx);
    }

    fn evict_tail(&mut self) {
        let Some(idx) = self.tail else {
            return;
        };
        self.detach(idx);
        if let Some(entry) = self.slots[idx].take() {
            self.bytes = self.bytes.saturating_sub(entry.weight);
            self.map.remove(&entry.key);
            self.free.push(idx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evicts_least_recently_used_by_bytes_and_count() {
        let mut lru = ByteLru::new(100, 3);
        lru.insert(1u32, "a", 40);
        lru.insert(2u32, "b", 40);
        assert_eq!(lru.get(&1), Some(&"a"));
        // Inserting 40 bytes exceeds 100 -> evicts 2 (LRU), keeps 1.
        lru.insert(3u32, "c", 40);
        assert_eq!(lru.len(), 2);
        assert_eq!(lru.bytes(), 80);
        assert!(lru.get(&2).is_none());
        assert_eq!(lru.get(&1), Some(&"a"));
        assert_eq!(lru.get(&3), Some(&"c"));
    }
}
