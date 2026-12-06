use ratatui::layout::Rect;

use crate::transcompile::SceneElementId;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HitInteraction {
    /// Rendered source provenance only; no focus or activation.
    ReadOnly,
    Focus,
    Activate,
    Unavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HitRegion {
    pub scene_id: SceneElementId,
    pub rect: Rect,
    pub interaction: HitInteraction,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HitMap {
    regions: Vec<HitRegion>,
}

impl HitMap {
    pub fn replace(&mut self, regions: Vec<HitRegion>) {
        self.regions = regions;
    }

    pub fn hit(&self, x: u16, y: u16) -> Option<HitRegion> {
        self.regions
            .iter()
            .rev()
            .find(|region| contains(region.rect, x, y))
            .copied()
    }
}

/// Screen direction for spatial focus movement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Up,
    Down,
    Left,
    Right,
}

impl HitMap {
    /// The nearest focusable rendered control in `direction` from `from`.
    /// Left/Right stay on the same terminal row when possible; Up/Down take
    /// the nearest row first and then the horizontally closest control.
    pub fn neighbor(&self, from: SceneElementId, direction: Direction) -> Option<SceneElementId> {
        let origin = self
            .regions
            .iter()
            .find(|region| region.scene_id == from)?
            .rect;
        let mid = |rect: Rect| i32::from(rect.x) * 2 + i32::from(rect.width);
        let (ox, oy) = (mid(origin), i32::from(origin.y));
        self.regions
            .iter()
            .filter(|region| {
                region.scene_id != from && region.interaction != HitInteraction::ReadOnly
            })
            .filter_map(|region| {
                let rect = region.rect;
                let (x, y) = (mid(rect), i32::from(rect.y));
                let same_row = rect.y < origin.y + origin.height && origin.y < rect.y + rect.height;
                let key = match direction {
                    Direction::Up if rect.y + rect.height <= origin.y => {
                        (0, oy - y, (x - ox).abs())
                    }
                    Direction::Down if rect.y >= origin.y + origin.height => {
                        (0, y - oy, (x - ox).abs())
                    }
                    Direction::Left if rect.x + rect.width <= origin.x => {
                        (i32::from(!same_row), (y - oy).abs(), ox - x)
                    }
                    Direction::Right if rect.x >= origin.x + origin.width => {
                        (i32::from(!same_row), (y - oy).abs(), x - ox)
                    }
                    _ => return None,
                };
                Some((key, region.scene_id))
            })
            .min_by_key(|(key, _)| *key)
            .map(|(_, id)| id)
    }
}

fn contains(rect: Rect, x: u16, y: u16) -> bool {
    x >= rect.x
        && x < rect.x.saturating_add(rect.width)
        && y >= rect.y
        && y < rect.y.saturating_add(rect.height)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hit_testing_uses_terminal_rectangles_and_runtime_ids() {
        let expected = SceneElementId::new(7);
        let mut map = HitMap::default();
        map.replace(vec![HitRegion {
            scene_id: expected,
            rect: Rect::new(4, 3, 12, 2),
            interaction: HitInteraction::Activate,
        }]);

        assert_eq!(map.hit(4, 3).unwrap().scene_id, expected);
        assert_eq!(map.hit(15, 4).unwrap().scene_id, expected);
        assert!(map.hit(16, 4).is_none());
        assert!(map.hit(5, 5).is_none());
    }

    #[test]
    fn neighbor_prefers_the_same_row_and_skips_read_only_text() {
        let region = |id: u64, x, y, w, interaction| HitRegion {
            scene_id: SceneElementId::new(id),
            rect: Rect::new(x, y, w, 1),
            interaction,
        };
        let mut map = HitMap::default();
        map.replace(vec![
            region(1, 2, 10, 10, HitInteraction::Focus),
            region(2, 30, 10, 8, HitInteraction::Activate),
            region(3, 14, 11, 8, HitInteraction::Activate),
            region(4, 14, 10, 8, HitInteraction::ReadOnly),
            region(5, 2, 4, 10, HitInteraction::Activate),
        ]);
        let id = SceneElementId::new;
        assert_eq!(map.neighbor(id(1), Direction::Right), Some(id(2)));
        assert_eq!(map.neighbor(id(1), Direction::Up), Some(id(5)));
        assert_eq!(map.neighbor(id(1), Direction::Down), Some(id(3)));
        assert_eq!(map.neighbor(id(1), Direction::Left), None);
    }
}
