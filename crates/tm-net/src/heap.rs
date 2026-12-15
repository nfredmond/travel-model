//! Priority queue based on a minimum 4-ary heap, ported from AequilibraE 1.7.2
//! `paths/cython/pq_4ary_heap.pyx`.
//!
//! The heap and the Dijkstra kernel that uses it derive from code by
//! François Pacull, distributed with this notice:
//!
//! ```text
//! author : François Pacull
//! email: francois.pacull@architecture-performance.fr
//! copyright : Architecture & Performance
//! license :
//!
//! MIT License
//!
//! Copyright (c) 2022 Architecture & Performance
//!
//! Permission is hereby granted, free of charge, to any person obtaining a copy
//! of this software and associated documentation files (the "Software"), to deal
//! in the Software without restriction, including without limitation the rights
//! to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
//! copies of the Software, and to permit persons to whom the Software is
//! furnished to do so, subject to the following conditions:
//!
//! The above copyright notice and this permission notice shall be included in all
//! copies or substantial portions of the Software.
//!
//! THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
//! IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
//! FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
//! AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
//! LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
//! OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
//! SOFTWARE.
//! ```
//!
//! Tie rules matter, because Sioux Falls free-flow times are integers: sift-up
//! swaps only when the parent key is strictly greater (`pq_4ary_heap.pyx:332`),
//! and sift-down scans children 4, 3, 2, 1 with strict less-than
//! (`pq_4ary_heap.pyx:259-301`).

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ElementState {
    Scanned,
    NotInHeap,
    InHeap,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Element {
    pub key: f64,
    pub state: ElementState,
    pub node_idx: usize,
}

/// Minimum 4-ary heap over a fixed set of elements `0..length`.
pub(crate) struct PriorityQueue {
    /// Number of elements in the arrays (maximum heap size).
    pub length: usize,
    /// Number of elements currently in the heap.
    pub size: usize,
    /// Tree array: `a[node] = element`.
    a: Vec<usize>,
    pub elements: Vec<Element>,
}

impl PriorityQueue {
    /// `init_heap` (`pq_4ary_heap.pyx:58-75`).
    pub fn new(length: usize) -> Self {
        PriorityQueue {
            length,
            size: 0,
            a: vec![length; length],
            elements: vec![
                Element {
                    key: f64::INFINITY,
                    state: ElementState::NotInHeap,
                    node_idx: length
                };
                length
            ],
        }
    }

    /// `insert` (`pq_4ary_heap.pyx:102-122`).
    pub fn insert(&mut self, element_idx: usize, key: f64) {
        let node_idx = self.size;
        self.size += 1;
        self.elements[element_idx].state = ElementState::InHeap;
        self.elements[element_idx].node_idx = node_idx;
        self.a[node_idx] = element_idx;
        self.decrease_key_from_node_index(node_idx, key);
    }

    /// `decrease_key` (`pq_4ary_heap.pyx:125-141`).
    pub fn decrease_key(&mut self, element_idx: usize, key_new: f64) {
        let node_idx = self.elements[element_idx].node_idx;
        self.decrease_key_from_node_index(node_idx, key_new);
    }

    /// `extract_min` (`pq_4ary_heap.pyx:178-210`).
    pub fn extract_min(&mut self) -> usize {
        let element_idx = self.a[0];
        let node_idx = self.size - 1;
        self.exchange_nodes(0, node_idx);
        self.elements[element_idx].state = ElementState::Scanned;
        self.elements[element_idx].node_idx = self.length;
        self.a[node_idx] = self.length;
        self.size -= 1;
        self.min_heapify(0);
        element_idx
    }

    fn key_at(&self, node: usize) -> f64 {
        self.elements[self.a[node]].key
    }

    /// `_exchange_nodes` (`pq_4ary_heap.pyx:212-231`).
    fn exchange_nodes(&mut self, node_i: usize, node_j: usize) {
        let element_i = self.a[node_i];
        let element_j = self.a[node_j];
        self.a[node_i] = element_j;
        self.a[node_j] = element_i;
        self.elements[element_j].node_idx = node_i;
        self.elements[element_i].node_idx = node_j;
    }

    /// `_min_heapify` (`pq_4ary_heap.pyx:234-307`). Children are scanned
    /// from the fourth to the first with strict less-than, so on equal keys
    /// the lowest-numbered child wins only if it is strictly smaller than the
    /// current best; this mirrors the upstream order exactly.
    fn min_heapify(&mut self, node_idx: usize) {
        if self.size == 0 {
            return;
        }
        let mut i = node_idx;
        loop {
            let c1 = 4 * i + 1;
            let c2 = c1 + 1;
            let c3 = c2 + 1;
            let c4 = c3 + 1;
            let mut s = i;
            let mut val_min = self.key_at(s);
            if c4 < self.size {
                let v = self.key_at(c4);
                if v < val_min {
                    s = c4;
                    val_min = v;
                }
                let v = self.key_at(c3);
                if v < val_min {
                    s = c3;
                    val_min = v;
                }
                let v = self.key_at(c2);
                if v < val_min {
                    s = c2;
                    val_min = v;
                }
                let v = self.key_at(c1);
                if v < val_min {
                    s = c1;
                }
            } else if c3 < self.size {
                let v = self.key_at(c3);
                if v < val_min {
                    s = c3;
                    val_min = v;
                }
                let v = self.key_at(c2);
                if v < val_min {
                    s = c2;
                    val_min = v;
                }
                let v = self.key_at(c1);
                if v < val_min {
                    s = c1;
                }
            } else if c2 < self.size {
                let v = self.key_at(c2);
                if v < val_min {
                    s = c2;
                    val_min = v;
                }
                let v = self.key_at(c1);
                if v < val_min {
                    s = c1;
                }
            } else if c1 < self.size {
                let v = self.key_at(c1);
                if v < val_min {
                    s = c1;
                }
            }
            if s != i {
                self.exchange_nodes(i, s);
                i = s;
            } else {
                break;
            }
        }
    }

    /// `_decrease_key_from_node_index` (`pq_4ary_heap.pyx:310-336`): swap with
    /// the parent only while the parent key is strictly greater.
    fn decrease_key_from_node_index(&mut self, node_idx: usize, key_new: f64) {
        let mut i = node_idx;
        let e = self.a[i];
        self.elements[e].key = key_new;
        while i > 0 {
            let j = (i - 1) / 4;
            let key_j = self.key_at(j);
            if key_j > key_new {
                self.exchange_nodes(i, j);
                i = j;
            } else {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_in_key_order() {
        let keys = [5.0, 3.0, 9.0, 1.0, 7.0, 3.0, 2.0, 8.0, 6.0, 4.0];
        let mut q = PriorityQueue::new(keys.len());
        for (i, &k) in keys.iter().enumerate() {
            q.insert(i, k);
        }
        let mut out = Vec::new();
        while q.size > 0 {
            let e = q.extract_min();
            out.push(q.elements[e].key);
        }
        let mut sorted = keys.to_vec();
        sorted.sort_by(f64::total_cmp);
        assert_eq!(out, sorted);
    }

    #[test]
    fn equal_keys_follow_tree_positions() {
        // Five equal keys inserted in order 0..5: no sift-up happens, so the
        // root is element 0; after extraction the last leaf (element 4) moves
        // to the root and stays there because no child is strictly smaller.
        let mut q = PriorityQueue::new(5);
        for i in 0..5 {
            q.insert(i, 1.0);
        }
        assert_eq!(q.extract_min(), 0);
        assert_eq!(q.extract_min(), 4);
        assert_eq!(q.extract_min(), 3);
        assert_eq!(q.extract_min(), 2);
        assert_eq!(q.extract_min(), 1);
    }
}
