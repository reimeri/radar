use std::{collections::HashMap, hash::Hash, ops::Range};
pub struct List<Id = usize> {
    pub order: Vec<Id>,
    positions: HashMap<Id, usize>,
    heights: Vec<f32>,
    tree: Vec<f64>,
    pub offset: f32,
    pub viewport: f32,
    overscan: Option<f32>,
}
impl<Id> Default for List<Id> {
    fn default() -> Self {
        Self {
            order: Vec::new(),
            positions: HashMap::new(),
            heights: Vec::new(),
            tree: Vec::new(),
            offset: 0.,
            viewport: 0.,
            overscan: None,
        }
    }
}
impl<Id: Copy + Eq + Hash> List<Id> {
    pub fn with_overscan(pixels: f32) -> Self {
        Self {
            overscan: Some(pixels),
            ..Self::default()
        }
    }
    pub(crate) fn viewport_height(&self) -> f32 {
        if self.overscan.is_some() && self.viewport > 0. {
            self.viewport
        } else {
            self.viewport.max(600.)
        }
    }

    fn anchor(&self) -> Option<(Id, f32)> {
        let index = self.at(self.offset);
        self.order
            .get(index)
            .map(|&id| (id, self.offset - self.prefix(index)))
    }

    fn restore_anchor(&mut self, anchor: Option<(Id, f32)>) {
        if let Some((id, inside)) = anchor
            && let Some(&index) = self.positions.get(&id)
        {
            self.offset = self.prefix(index) + inside;
        }
        self.offset = self.offset.min((self.total() - self.viewport).max(0.));
    }

    pub fn reset(&mut self, rows: impl IntoIterator<Item = (Id, f32)>) {
        let (order, mut heights): (Vec<_>, Vec<_>) = rows.into_iter().unzip();
        if order == self.order {
            self.restore_anchor(None);
            return;
        }

        let anchor = self.anchor();
        for (id, height) in order.iter().zip(&mut heights) {
            if let Some(&index) = self.positions.get(id) {
                *height = self.heights[index];
            }
        }
        self.order = order;
        self.heights = heights;
        self.positions.clear();
        self.positions
            .extend(self.order.iter().enumerate().map(|(i, &id)| (id, i)));
        self.tree = vec![0.; self.order.len() + 1];
        for i in 1..self.tree.len() {
            self.tree[i] += f64::from(self.heights[i - 1]);
            let parent = i + (i & i.wrapping_neg());
            if parent < self.tree.len() {
                self.tree[parent] += self.tree[i];
            }
        }
        self.restore_anchor(anchor);
    }

    pub fn replace_tail(&mut self, start: usize, rows: impl IntoIterator<Item = (Id, f32)>) {
        let anchor = self.anchor();
        let known: HashMap<_, _> = self.order[start..]
            .iter()
            .copied()
            .zip(self.heights[start..].iter().copied())
            .collect();
        for id in &self.order[start..] {
            self.positions.remove(id);
        }
        self.order.truncate(start);
        self.heights.truncate(start);
        self.tree.truncate(start + 1);
        for (id, estimate) in rows {
            self.push(id, known.get(&id).copied().unwrap_or(estimate));
        }
        self.restore_anchor(anchor);
    }

    pub fn push(&mut self, id: Id, height: f32) {
        let index = self.order.len();
        let i = index + 1;
        let value = f64::from(height) + self.sum(index) - self.sum(i - (i & i.wrapping_neg()));
        if self.tree.is_empty() {
            self.tree.push(0.);
        }
        self.positions.insert(id, index);
        self.order.push(id);
        self.heights.push(height);
        self.tree.push(value);
    }
    fn add(&mut self, index: usize, delta: f64) {
        let mut i = index + 1;
        while i < self.tree.len() {
            self.tree[i] += delta;
            i += i & i.wrapping_neg();
        }
    }
    pub fn prefix(&self, end: usize) -> f32 {
        self.sum(end) as f32
    }
    fn sum(&self, end: usize) -> f64 {
        let mut i = end;
        let mut sum = 0.;
        while i > 0 {
            sum += self.tree[i];
            i -= i & i.wrapping_neg();
        }
        sum
    }
    pub fn total(&self) -> f32 {
        self.prefix(self.order.len())
    }
    pub fn at(&self, offset: f32) -> usize {
        let mut index = 0;
        let mut sum = 0.;
        let mut bit = self.order.len().next_power_of_two();
        while bit > 0 {
            let next = index + bit;
            if next < self.tree.len() && (sum + self.tree[next]) as f32 <= offset {
                index = next;
                sum += self.tree[next];
            }
            bit >>= 1;
        }
        index.min(self.order.len())
    }
    pub fn position(&self, id: Id) -> Option<usize> {
        self.positions.get(&id).copied()
    }
    pub fn height(&self, position: usize) -> f32 {
        self.heights[position]
    }
    pub fn visible(&self) -> Range<usize> {
        self.visible_at(self.offset, self.viewport_height())
    }
    pub fn visible_at(&self, offset: f32, height: f32) -> Range<usize> {
        let margin = self.overscan.unwrap_or(height);
        let start = self
            .at((offset - margin).max(0.))
            .min(self.order.len().saturating_sub(1));
        let end = (self.at(offset + height + margin) + 1).min(self.order.len());
        start..end
    }
    pub fn measure(&mut self, id: Id, height: f32) -> bool {
        let Some(&index) = self.positions.get(&id) else {
            return false;
        };
        let height = height.max(1.);
        let delta = f64::from(height) - f64::from(self.heights[index]);
        if delta.abs() < 0.5 {
            return false;
        }
        let before = self.prefix(index + 1) <= self.offset;
        self.heights[index] = height;
        self.add(index, delta);
        if before {
            self.offset = (self.offset + delta as f32).max(0.);
        }
        before
    }
    pub fn end(&mut self) {
        self.offset = (self.total() - self.viewport_height()).max(0.);
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fractional_measurements_accumulate_without_losing_small_deltas() {
        let mut list = List::default();
        let heights: Vec<_> = (0..512).map(|i| 80_000.25 + (i % 3) as f32).collect();
        list.reset(heights.iter().copied().enumerate());
        let mut expected = 0.0_f64;
        for (i, height) in heights.into_iter().enumerate() {
            list.measure(i, height + 0.75);
            assert_eq!(list.prefix(i), expected as f32);
            assert_eq!(list.at(expected as f32), i);
            expected += f64::from(height) + 0.75;
        }
        assert_eq!(list.total(), expected as f32);
    }
    #[test]
    fn fixed_chat_margin_respects_small_viewports_edges_and_tail() {
        let overscan = 120.;
        let row_height = 30.;
        let mut chat = List::with_overscan(overscan);
        chat.reset((0..200).map(|i| (i, row_height)));
        chat.offset = 1500.;
        let before_viewport = chat.visible();

        chat.viewport = 240.;
        let small_viewport = chat.visible();
        assert!(
            small_viewport.len() < before_viewport.len(),
            "small known viewport should mount fewer rows than the unknown-viewport fallback"
        );

        let assert_covers = |list: &List| {
            let visible = list.visible();
            assert!(!visible.is_empty());
            let margin_start = (list.offset - overscan).max(0.);
            let margin_end = (list.offset + list.viewport + overscan).min(list.total());
            assert!(list.prefix(visible.start) <= margin_start);
            assert!(list.prefix(visible.end) >= margin_end);
            let max_rows = ((list.viewport + 2. * overscan) / row_height).ceil() as usize + 3;
            assert!(
                visible.len() <= max_rows,
                "mounted count {} exceeds bound {max_rows}",
                visible.len()
            );
        };

        for offset in [1500., 1511., 4017., 0.] {
            chat.offset = offset;
            assert_covers(&chat);
        }
        assert_eq!(chat.visible().start, 0);

        chat.end();
        assert_covers(&chat);
        assert_eq!(chat.visible().end, 200);
        assert!((chat.offset - (chat.total() - chat.viewport)).abs() < 0.5);

        let mut sidebar = List::default();
        sidebar.reset((0..200).map(|i| (i, row_height)));
        sidebar.viewport = 240.;
        sidebar.offset = 1500.;
        assert!(
            sidebar.visible().len() > small_viewport.len(),
            "default viewport-sized overscan mounts a wider window than fixed chat overscan"
        );
        assert!(sidebar.prefix(sidebar.visible().start) <= sidebar.offset);
        assert!(sidebar.prefix(sidebar.visible().end) >= sidebar.offset + sidebar.viewport);
    }

    #[test]
    fn fixed_margin_covers_tall_rows_and_preserves_anchor_when_rows_shrink() {
        let mut list = List::with_overscan(120.);
        list.reset([(0, 2000.), (1, 25.), (2, 900.), (3, 40.), (4, 1000.)]);
        list.viewport = 300.;
        list.offset = 800.;
        assert_eq!(list.visible(), 0..1, "one tall detail row spans both edges");
        list.offset = 2150.;
        let inside = list.offset - list.prefix(2);
        assert!(list.measure(0, 1000.));
        assert_eq!(list.offset - list.prefix(2), inside);
        assert!(list.visible().contains(&2));
        assert!(list.prefix(list.visible().end) >= list.offset + list.viewport);

        list.viewport = 2100.;
        list.reset([(0, 40.), (1, 50.), (2, 60.), (3, 70.), (4, 80.)]);
        assert_eq!(list.at(990.), 0);
        assert_eq!(list.at(1010.), 1);
        assert!((860.0..870.0).contains(&list.offset));

        list.reset([]);
        assert_eq!(list.visible(), 0..0);
    }

    #[test]
    fn replacing_activity_tail_retains_measurements_and_scroll_anchor() {
        let mut list = List::default();
        list.reset([
            (0, 120.),
            (1, 32.),
            (2, 24.),
            (3, 24.),
            (4, 120.),
            (5, 900.),
        ]);
        list.viewport = 100.;
        list.measure(3, 311.);
        list.offset = list.prefix(3) + 11.;
        list.replace_tail(1, [(1, 30.), (7, 30.), (3, 30.), (4, 120.), (5, 900.)]);
        assert_eq!(list.offset, 120. + 32. + 30. + 11.);
        assert_eq!(list.prefix(4) - list.prefix(3), 311.);
        assert_eq!(list.total(), 120. + 32. + 30. + 311. + 120. + 900.);
        list.replace_tail(1, [(1, 30.), (4, 120.), (5, 900.)]);
        assert_eq!(list.order, vec![0, 1, 4, 5]);
        assert_eq!(list.total(), 1172.);
    }

    #[test]
    fn asymmetric_heights_bound_visible_work_and_preserve_anchor() {
        let mut list = List::default();
        list.reset((0..20000).map(|i| (i, if i % 3 == 0 { 41. } else { 173. })));
        list.viewport = 700.;
        list.offset = list.prefix(15000) + 11.;
        let original = list.offset;
        assert!(list.visible().len() < 60);
        assert!(list.measure(20, 273.));
        assert_eq!(list.offset, original + 100.);
        assert!(list.visible().contains(&15000));
        let offset = list.offset;
        assert!(!list.measure(15002, 55.));
        assert!((list.height(15002) - 55.).abs() < 1.);
        assert!((list.offset - offset).abs() < 1.);
        list.end();
        assert_eq!(list.visible().end, 20000);
    }
}
