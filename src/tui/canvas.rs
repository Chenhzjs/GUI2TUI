//! Geometric scene canvas: a presentation-only arrangement of scene elements
//! that preserves the GUI's spatial topology.
//!
//! Accessibility extents of the scene's controls are *binarized*: every
//! rectangle becomes occupied cells of an axis projection profile. A recursive
//! XY-cut then splits the occupied set along empty gutters, giving the same
//! rows and columns the GUI shows (header, side panes, content, composer row,
//! status). Items on one visual line stay on one terminal line, so an action
//! remains beside the control it belongs to.
//!
//! Geometry only decides *topology and order*. Terminal sizes come from the
//! terminal payload of each block (minimum/natural cell widths and line
//! counts), never from proportional pixel scaling. Roles, capabilities,
//! bindings and scopes are untouched; every element keeps its scene binding.

use std::collections::{HashMap, HashSet};

use crate::{
    semantic::{RuntimeNodeId, SemanticNode, SemanticRole, SemanticState},
    transcompile::{
        SceneElementId, SceneElementKind, SpatialBounds, SpatialEvidenceIndex, TuiScene,
    },
};

/// Minimum number of placed elements before the canvas is trusted. Smaller
/// geometric evidence falls back to the semantic region renderer.
const MIN_PLACED: usize = 3;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CanvasNode {
    Block(usize),
    /// Children stacked top to bottom (a horizontal cut in the GUI).
    Rows(Vec<CanvasNode>),
    /// Children side by side (a vertical cut in the GUI).
    Columns(Vec<CanvasNode>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CanvasBlock {
    pub title: Option<String>,
    /// Visual lines; each line holds elements in left-to-right GUI order.
    pub lines: Vec<Vec<SceneElementId>>,
    /// Should receive spare terminal rows (payload or a long list).
    pub flex: bool,
    /// Holds a tall payload (document, multi-line text, graphic) and takes
    /// width priority over supporting columns.
    pub payload: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SceneCanvas {
    pub root: CanvasNode,
    pub blocks: Vec<CanvasBlock>,
    /// Focusable elements in visual reading order (blocks, lines, x).
    pub order: Vec<SceneElementId>,
    /// Elements that sit in a centred or trailing cluster of their GUI line,
    /// separated from the leading cluster by a wide empty gap.
    pub align: HashMap<SceneElementId, Align>,
    /// Display labels for controls without an accessible name, taken from
    /// the visible text the control sits on. Presentation only.
    pub labels: HashMap<SceneElementId, String>,
    stamp: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Align {
    Center,
    Right,
}

impl SceneCanvas {
    pub fn stamp(&self) -> u64 {
        self.stamp
    }

    pub fn block_of(&self, element: SceneElementId) -> Option<usize> {
        self.blocks
            .iter()
            .position(|block| block.lines.iter().any(|line| line.contains(&element)))
    }

    /// First focusable element of each block, in block order.
    pub fn block_entries(&self, scene: &TuiScene) -> Vec<(usize, SceneElementId)> {
        let mut entries = Vec::new();
        collect_block_order(&self.root, &mut |index| {
            if let Some(first) = self.blocks[index]
                .lines
                .iter()
                .flatten()
                .copied()
                .find(|id| scene.element(*id).is_some_and(|e| e.is_focusable()))
            {
                entries.push((index, first));
            }
        });
        entries
    }
}

fn collect_block_order(node: &CanvasNode, visit: &mut impl FnMut(usize)) {
    match node {
        CanvasNode::Block(index) => visit(*index),
        CanvasNode::Rows(children) | CanvasNode::Columns(children) => {
            for child in children {
                collect_block_order(child, visit);
            }
        }
    }
}

/// Cheap identity of the inputs; the canvas is recomposed only when it changes.
pub fn canvas_stamp(scene: &TuiScene, evidence: &SpatialEvidenceIndex) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    scene.elements.len().hash(&mut hasher);
    for element in &scene.elements {
        element.id.get().hash(&mut hasher);
        std::mem::discriminant(&element.kind).hash(&mut hasher);
        element.sources.hash(&mut hasher);
        element.label().hash(&mut hasher);
        element.binding.is_some().hash(&mut hasher);
        element.is_focusable().hash(&mut hasher);
    }
    evidence.generation.hash(&mut hasher);
    evidence.metrics.candidate_nodes.hash(&mut hasher);
    evidence.metrics.elapsed.hash(&mut hasher);
    hasher.finish()
}

#[derive(Clone, Copy, Debug)]
struct Rect {
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
}

impl Rect {
    fn from_bounds(b: SpatialBounds) -> Option<Self> {
        (b.width > 0 && b.height > 0).then_some(Self {
            x0: b.x,
            y0: b.y,
            x1: b.x + b.width,
            y1: b.y + b.height,
        })
    }
    fn union(self, other: Self) -> Self {
        Self {
            x0: self.x0.min(other.x0),
            y0: self.y0.min(other.y0),
            x1: self.x1.max(other.x1),
            y1: self.y1.max(other.y1),
        }
    }
    fn height(self) -> i32 {
        self.y1 - self.y0
    }
    fn width(self) -> i32 {
        self.x1 - self.x0
    }
    fn area(self) -> i64 {
        i64::from(self.width()) * i64::from(self.height())
    }
    fn contains_center(self, other: Self) -> bool {
        let cx = (other.x0 + other.x1) / 2;
        let cy = (other.y0 + other.y1) / 2;
        cx >= self.x0 && cx < self.x1 && cy >= self.y0 && cy < self.y1
    }
    fn interval(self, axis: Axis) -> (i32, i32) {
        match axis {
            Axis::X => (self.x0, self.x1),
            Axis::Y => (self.y0, self.y1),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Axis {
    X,
    Y,
}

struct Item {
    id: SceneElementId,
    rect: Rect,
    tall: bool,
    /// Semantic ancestors of the element's primary source (nearest first).
    ancestors: Vec<RuntimeNodeId>,
}

/// Trusted rectangles of semantic containers, used as cut obstacles.
type Containers = HashMap<RuntimeNodeId, Rect>;

fn presentable(kind: &SceneElementKind) -> bool {
    !matches!(
        kind,
        SceneElementKind::CommandHeader { .. } | SceneElementKind::Unsupported { .. }
    )
}

/// Compose a canvas, or `None` when trusted geometry is too sparse.
pub fn compose(
    scene: &TuiScene,
    tree: &SemanticNode,
    evidence: &SpatialEvidenceIndex,
) -> Option<SceneCanvas> {
    let stamp = canvas_stamp(scene, evidence);
    let mut parents = HashMap::new();
    let mut nodes = HashMap::new();
    index_tree(tree, None, &mut parents, &mut nodes);

    // Window frame: the largest trusted rectangle among top-level windows.
    let window = tree
        .children
        .iter()
        .chain(std::iter::once(tree))
        .filter(|node| matches!(node.role, SemanticRole::Window | SemanticRole::Dialog))
        .filter_map(|node| {
            evidence
                .trusted_bounds(node.runtime_id)
                .and_then(Rect::from_bounds)
        })
        .max_by_key(|rect| rect.area());

    let mut placed: Vec<Item> = Vec::new();
    let mut unplaced: Vec<SceneElementId> = Vec::new();
    // Visible-but-not-showing subtrees (a preloaded background page, a
    // hidden stack page) are not on screen in the GUI either.
    let has_state = |node: &SemanticNode, name: &str| {
        node.states
            .iter()
            .any(|state| matches!(state, SemanticState::Other(value) if value == name))
    };
    // Only when the backend reports `showing` at all is its absence evidence.
    let reports_showing = nodes.values().any(|node| has_state(node, "showing"));
    let off_screen = |id: RuntimeNodeId| {
        // A backend may report screen extents without an explicit showing
        // flag. Use trusted extents for layout when visibility is unknown.
        let not_showing = reports_showing
            && evidence.trusted_bounds(id).is_none()
            && nodes
                .get(&id)
                .is_some_and(|node| !has_state(node, "showing"));
        not_showing
            || std::iter::once(id)
                .chain(ancestors(id, &parents))
                .filter_map(|id| nodes.get(&id))
                .any(|node| {
                    has_state(node, "hidden")
                        || (has_state(node, "visible") && !has_state(node, "showing"))
                })
    };
    for element in scene.elements.iter().filter(|e| presentable(&e.kind)) {
        if element
            .sources
            .first()
            .is_some_and(|source| off_screen(*source))
        {
            continue;
        }
        let rect = element
            .sources
            .iter()
            .filter_map(|source| evidence.trusted_bounds(*source).and_then(Rect::from_bounds))
            .reduce(Rect::union);
        let rect = rect.filter(|rect| {
            // Off-window or degenerate extents are not layout evidence.
            window.is_none_or(|w| rect.contains_center_in(w))
        });
        match rect {
            Some(rect) => placed.push(Item {
                id: element.id,
                rect,
                ancestors: element
                    .sources
                    .first()
                    .map(|source| ancestors(*source, &parents))
                    .unwrap_or_default(),
                tall: matches!(
                    element.kind,
                    SceneElementKind::DocumentSummary { .. }
                        | SceneElementKind::OpaqueContent { .. }
                ),
            }),
            None => unplaced.push(element.id),
        }
    }
    if placed.len() < MIN_PLACED {
        return None;
    }
    // Line height estimate: median height of placed items.
    let mut heights: Vec<i32> = placed.iter().map(|item| item.rect.height()).collect();
    heights.sort_unstable();
    let line_height = heights[heights.len() / 2].max(8);
    for item in &mut placed {
        // A tall caption-only group is a frame, not payload that needs space.
        let caption = scene
            .element(item.id)
            .is_some_and(|element| matches!(element.kind, SceneElementKind::Group { .. }));
        if item.rect.height() > line_height * 4 && !caption {
            item.tall = true;
        }
    }

    // Frames: an element whose rectangle holds other elements (a list owner,
    // a container summary) is not a cut participant. It is attached in front
    // of the first element it contains so it stays beside its content.
    let content_kind = |id: SceneElementId| {
        scene.element(id).is_some_and(|element| {
            matches!(
                element.kind,
                SceneElementKind::DocumentSummary { .. } | SceneElementKind::OpaqueContent { .. }
            )
        })
    };
    let holds_others = |outer: &Item| {
        placed.iter().any(|inner| {
            inner.id != outer.id
                && outer.rect.area() > inner.rect.area() * 2
                && outer.rect.contains_center(inner.rect)
        })
    };
    let frame_ids: HashSet<SceneElementId> = placed
        .iter()
        .filter(|outer| !content_kind(outer.id) && holds_others(outer))
        .map(|item| item.id)
        .collect();
    // A document that also holds controls (a web page) is the background of
    // those controls; its text is hosted in its largest block later.
    let content_frame_ids: HashSet<SceneElementId> = placed
        .iter()
        .filter(|outer| content_kind(outer.id) && holds_others(outer))
        .map(|item| item.id)
        .collect();
    let mut frames: Vec<(SceneElementId, Rect)> = Vec::new();
    let mut content_frames: Vec<(SceneElementId, Rect)> = Vec::new();
    placed.retain(|item| {
        if frame_ids.contains(&item.id) {
            frames.push((item.id, item.rect));
            false
        } else if content_frame_ids.contains(&item.id) {
            content_frames.push((item.id, item.rect));
            false
        } else {
            true
        }
    });
    // Visible text lying on a control repeats it; text on an unnamed control
    // becomes that control's display label.
    let mut labels: HashMap<SceneElementId, String> = HashMap::new();
    let mut hidden_text: HashSet<SceneElementId> = HashSet::new();
    for text in &placed {
        let Some(text_element) = scene
            .element(text.id)
            .filter(|element| element.binding.is_none())
        else {
            continue;
        };
        let words = match &text_element.kind {
            SceneElementKind::Text { text } | SceneElementKind::Status { text } => text,
            SceneElementKind::Group { label } => label,
            _ => continue,
        };
        let words = words
            .trim()
            .trim_start_matches(['•', '·', '-', '*', '◦'])
            .trim();
        if words.is_empty() {
            continue;
        }
        for control in &placed {
            let Some(element) = scene.element(control.id) else {
                continue;
            };
            if control.id == text.id || !element.is_focusable() || labels.contains_key(&control.id)
            {
                continue;
            }
            let overlap = text.rect.intersection_area(control.rect);
            if overlap * 10 < text.rect.area().min(control.rect.area()) * 6 {
                continue;
            }
            let unnamed = element
                .sources
                .first()
                .and_then(|source| nodes.get(source))
                .is_some_and(|node| node.name.as_deref().is_none_or(|n| n.trim().is_empty()));
            let normalize = |text: &str| {
                text.chars()
                    .map(|c| {
                        if c.is_alphanumeric() {
                            c.to_ascii_lowercase()
                        } else {
                            ' '
                        }
                    })
                    .collect::<String>()
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
            };
            let label = normalize(element.label());
            if unnamed {
                labels.insert(control.id, words.to_owned());
                hidden_text.insert(text.id);
                break;
            }
            let lower = normalize(words);
            if !label.is_empty() && (label.contains(&lower) || lower.contains(&label)) {
                hidden_text.insert(text.id);
                break;
            }
        }
    }
    // Overlapping decorative labels can repeat a control. A binding remains
    // independently reachable even when its label and extent match another.
    let clean = |text: &str| {
        text.trim()
            .trim_start_matches(['•', '·', '-', '*', '◦'])
            .trim()
            .to_lowercase()
    };
    for outer in &placed {
        let Some(outer_element) = scene
            .element(outer.id)
            .filter(|element| element.binding.is_none())
        else {
            continue;
        };
        let outer_label = clean(outer_element.label());
        let duplicated = placed.iter().any(|inner| {
            inner.id != outer.id
                && outer.rect.area() >= inner.rect.area()
                && outer.rect.contains_center(inner.rect)
                && scene.element(inner.id).is_some_and(|element| {
                    clean(
                        labels
                            .get(&inner.id)
                            .map_or(element.label(), String::as_str),
                    ) == outer_label
                })
                && !hidden_text.contains(&inner.id)
        });
        if duplicated && !outer_label.is_empty() {
            hidden_text.insert(outer.id);
        }
    }
    // Stacked unbound captions with the identical rectangle read once.
    for (index, item) in placed.iter().enumerate() {
        let caption = |id: SceneElementId| {
            scene.element(id).is_some_and(|element| {
                element.binding.is_none() && matches!(element.kind, SceneElementKind::Group { .. })
            })
        };
        if caption(item.id)
            && placed[index + 1..].iter().any(|later| {
                caption(later.id)
                    && (later.rect.x0, later.rect.y0, later.rect.x1, later.rect.y1)
                        == (item.rect.x0, item.rect.y0, item.rect.x1, item.rect.y1)
            })
        {
            hidden_text.insert(item.id);
        }
    }
    placed.retain(|item| !hidden_text.contains(&item.id));
    if placed.len() < MIN_PLACED {
        return None;
    }
    // A bound document still needs a semantic-order anchor if its geometric
    // contents were collapsed when assembling the canvas.
    content_frames.retain(|(id, rect)| {
        if scene
            .element(*id)
            .is_some_and(|element| element.binding.is_some())
            && !placed.iter().any(|item| rect.contains_center(item.rect))
        {
            unplaced.push(*id);
            false
        } else {
            true
        }
    });

    let containers: Containers = placed
        .iter()
        .flat_map(|item| item.ancestors.iter().copied())
        .collect::<HashSet<_>>()
        .into_iter()
        .filter_map(|id| {
            evidence
                .trusted_bounds(id)
                .and_then(Rect::from_bounds)
                .map(|rect| (id, rect))
        })
        .collect();
    let mut blocks = Vec::new();
    let all: Vec<usize> = (0..placed.len()).collect();
    let root = cut(&placed, &containers, all, line_height, &mut blocks, 0);
    let root = simplify(root);

    // Attach frames before their first contained element; attach unplaced
    // elements after their scene-order predecessor.
    let mut block_lines: Vec<Vec<Vec<SceneElementId>>> = blocks
        .iter()
        .map(|lines: &Vec<Vec<usize>>| {
            lines
                .iter()
                .map(|line| line.iter().map(|index| placed[*index].id).collect())
                .collect()
        })
        .collect();
    // Unbound frames name blocks. A bound frame remains a row in front of
    // its contents, regardless of how its display kind handles focus.
    let mut frame_titles: Vec<(Rect, String)> = Vec::new();
    for (frame, rect) in frames {
        if !scene
            .element(frame)
            .is_some_and(|element| element.binding.is_some())
        {
            // Only an accessible name titles a block, never a role fallback.
            let named = scene
                .element(frame)
                .and_then(|element| element.sources.first())
                .and_then(|source| nodes.get(source))
                .is_some_and(|node| node.name.as_deref().is_some_and(|n| !n.trim().is_empty()));
            if let Some(element) = scene.element(frame).filter(|_| named) {
                let label = element.label().trim();
                if !label.is_empty() && label.chars().count() <= 40 {
                    frame_titles.push((rect, label.to_owned()));
                }
            }
            continue;
        }
        let target = placed
            .iter()
            .filter(|item| rect.contains_center(item.rect))
            .min_by_key(|item| (item.rect.y0, item.rect.x0))
            .map(|item| item.id);
        if let Some(target) = target {
            insert_relative(&mut block_lines, target, frame, false);
        } else {
            unplaced.push(frame);
        }
    }
    let scene_position: HashMap<SceneElementId, usize> = scene
        .elements
        .iter()
        .enumerate()
        .map(|(index, element)| (element.id, index))
        .collect();
    // Captions without geometry or binding have no place to stand beside.
    unplaced.retain(|id| {
        scene.element(*id).is_some_and(|element| {
            !matches!(element.kind, SceneElementKind::Group { .. }) || element.binding.is_some()
        })
    });
    unplaced.sort_by_key(|id| scene_position.get(id).copied().unwrap_or(usize::MAX));
    for id in unplaced {
        let position = scene_position.get(&id).copied().unwrap_or(0);
        let anchor = scene.elements[..position]
            .iter()
            .rev()
            .map(|element| element.id)
            .find(|candidate| {
                block_lines
                    .iter()
                    .flatten()
                    .any(|line| line.contains(candidate))
            });
        match anchor {
            Some(anchor) => insert_relative(&mut block_lines, anchor, id, true),
            None => {
                let next = scene.elements[position..]
                    .iter()
                    .map(|element| element.id)
                    .find(|candidate| {
                        block_lines
                            .iter()
                            .flatten()
                            .any(|line| line.contains(candidate))
                    });
                if let Some(next) = next {
                    insert_relative(&mut block_lines, next, id, false);
                }
            }
        }
    }

    let tall: HashSet<SceneElementId> = placed
        .iter()
        .filter(|item| item.tall)
        .map(|item| item.id)
        .collect();
    let canvas_blocks: Vec<CanvasBlock> = block_lines
        .into_iter()
        .map(|lines| {
            let payload = lines.iter().flatten().any(|id| tall.contains(id));
            CanvasBlock {
                title: None,
                flex: payload || lines.len() > 6,
                payload,
                lines,
            }
        })
        .collect();
    let mut canvas = SceneCanvas {
        root,
        blocks: canvas_blocks,
        order: Vec::new(),
        align: HashMap::new(),
        labels: HashMap::new(),
        stamp,
    };
    // Adjacent compact blocks merge only when one semantic container owns
    // exactly them (a sidebar's search and list); separate containers such
    // as a browser toolbar and a page header remain distinct boxes.
    let chains: HashMap<SceneElementId, Vec<RuntimeNodeId>> = placed
        .iter()
        .filter_map(|item| {
            let source = scene.element(item.id)?.sources.first().copied()?;
            let mut chain = vec![source];
            chain.extend(item.ancestors.iter().copied());
            Some((item.id, chain))
        })
        .collect();
    // Owner: the outermost ancestor of the block whose placed descendants all
    // sit in sibling blocks of the same run.
    let owner = |ids: &[SceneElementId], allowed: &HashSet<SceneElementId>| {
        let members: Vec<&Vec<RuntimeNodeId>> =
            ids.iter().filter_map(|id| chains.get(id)).collect();
        let (first, rest) = members.split_first()?;
        let start = first
            .iter()
            .position(|ancestor| rest.iter().all(|chain| chain.contains(ancestor)))?;
        let mut found = None;
        for ancestor in &first[start..] {
            let exclusive = chains
                .iter()
                .all(|(id, chain)| !chain.contains(ancestor) || allowed.contains(id));
            if !exclusive {
                break;
            }
            found = Some(*ancestor);
        }
        found
    };
    merge_compact_rows(&mut canvas, 40, &owner);
    let rect_of: HashMap<SceneElementId, Rect> =
        placed.iter().map(|item| (item.id, item.rect)).collect();
    // A document behind controls is read in the block with the largest
    // footprint inside it (a conversation log, a page body).
    for (content, rect) in content_frames {
        let host = canvas
            .blocks
            .iter()
            .enumerate()
            .filter_map(|(index, block)| {
                let footprint = block
                    .lines
                    .iter()
                    .flatten()
                    .filter_map(|id| rect_of.get(id).copied())
                    .filter(|member| rect.contains_center(*member))
                    .reduce(Rect::union)?
                    .area();
                Some((index, footprint))
            })
            .max_by_key(|(_, footprint)| *footprint)
            .map(|(index, _)| index);
        if let Some(host) = host {
            canvas.blocks[host].lines.insert(0, vec![content]);
            canvas.blocks[host].flex = true;
            canvas.blocks[host].payload = true;
        }
    }
    let span = window.unwrap_or_else(|| {
        placed
            .iter()
            .map(|item| item.rect)
            .reduce(Rect::union)
            .expect("placed items")
    });
    let split_gap = (span.width() / 6).max(line_height * 3);
    let mut align = HashMap::new();
    for line in canvas.blocks.iter().flat_map(|block| block.lines.iter()) {
        let rects: Vec<(SceneElementId, Rect)> = line
            .iter()
            .filter_map(|id| rect_of.get(id).map(|rect| (*id, *rect)))
            .collect();
        if rects.len() < 2 {
            continue;
        }
        let mut clusters: Vec<Vec<(SceneElementId, Rect)>> = vec![vec![rects[0]]];
        for pair in rects.windows(2) {
            if pair[1].1.x0 - pair[0].1.x1 > split_gap {
                clusters.push(Vec::new());
            }
            clusters.last_mut().expect("cluster").push(pair[1]);
        }
        let count = clusters.len();
        if count < 2 {
            continue;
        }
        for (index, cluster) in clusters.iter().enumerate().skip(1) {
            let kind = if index + 1 == count {
                Align::Right
            } else {
                Align::Center
            };
            for (id, _) in cluster {
                align.insert(*id, kind);
            }
        }
    }
    for block in &mut canvas.blocks {
        block.flex |= block.lines.len() > 6;
        let members: Vec<Rect> = block
            .lines
            .iter()
            .flatten()
            .filter_map(|id| rect_of.get(id).copied())
            .collect();
        // The smallest frame holding this block and nothing outside it.
        let framed = frame_titles
            .iter()
            .filter(|(rect, _)| {
                !members.is_empty()
                    && members.iter().all(|member| rect.contains_center(*member))
                    && placed
                        .iter()
                        .filter(|item| rect.contains_center(item.rect))
                        .all(|item| {
                            members.iter().any(|m| {
                                m.x0 == item.rect.x0
                                    && m.y0 == item.rect.y0
                                    && m.x1 == item.rect.x1
                                    && m.y1 == item.rect.y1
                            })
                        })
            })
            .filter(|(_, title)| {
                !block.lines.iter().flatten().any(|id| {
                    scene.element(*id).is_some_and(|element| {
                        element.is_focusable() && element.label().trim() == title
                    })
                })
            })
            .min_by_key(|(rect, _)| rect.area())
            .map(|(_, title)| title.clone());
        block.title = framed.or_else(|| block_title(scene, block, &parents, &nodes));
        // A leading caption repeating the title adds no information.
        if let Some(title) = &block.title
            && block.lines.len() > 1
            && block.lines[0].len() == 1
            && scene.element(block.lines[0][0]).is_some_and(|element| {
                matches!(
                    element.kind,
                    SceneElementKind::Text { .. } | SceneElementKind::Group { .. }
                ) && element.binding.is_none()
                    && element.label().trim() == title.as_str()
            })
        {
            block.lines.remove(0);
        }
    }
    let SceneCanvas {
        root,
        blocks: canvas_blocks,
        ..
    } = canvas;
    let mut order = Vec::new();
    collect_block_order(&root, &mut |index| {
        for id in canvas_blocks[index].lines.iter().flatten() {
            if scene.element(*id).is_some_and(|e| e.is_focusable()) {
                order.push(*id);
            }
        }
    });
    if std::env::var_os("GUI2TUI_CANVAS_DEBUG").is_some() {
        eprintln!("canvas root {root:?}");
        for (index, block) in canvas_blocks.iter().enumerate() {
            let lines: Vec<Vec<String>> = block
                .lines
                .iter()
                .map(|line| {
                    line.iter()
                        .map(|id| {
                            scene
                                .element(*id)
                                .map(|e| e.label().to_owned())
                                .unwrap_or_default()
                        })
                        .collect()
                })
                .collect();
            eprintln!(
                "canvas block {index} flex={} title={:?} {lines:?}",
                block.flex, block.title
            );
        }
    }
    Some(SceneCanvas {
        root,
        blocks: canvas_blocks,
        order,
        align,
        labels,
        stamp,
    })
}

impl Rect {
    fn contains_center_in(self, window: Rect) -> bool {
        window.contains_center(self)
    }
    fn intersection_area(self, other: Rect) -> i64 {
        let w = (self.x1.min(other.x1) - self.x0.max(other.x0)).max(0);
        let h = (self.y1.min(other.y1) - self.y0.max(other.y0)).max(0);
        i64::from(w) * i64::from(h)
    }
}

fn insert_relative(
    blocks: &mut [Vec<Vec<SceneElementId>>],
    anchor: SceneElementId,
    id: SceneElementId,
    after: bool,
) {
    for lines in blocks.iter_mut() {
        if let Some(line) = lines.iter().position(|line| line.contains(&anchor)) {
            let at = if after { line + 1 } else { line };
            lines.insert(at, vec![id]);
            return;
        }
    }
}

fn ancestors(
    mut id: RuntimeNodeId,
    parents: &HashMap<RuntimeNodeId, RuntimeNodeId>,
) -> Vec<RuntimeNodeId> {
    let mut out = Vec::new();
    while let Some(parent) = parents.get(&id) {
        out.push(*parent);
        id = *parent;
        if out.len() > 64 {
            break;
        }
    }
    out
}

/// Containers holding at least two, but not all, items of `set`. A cut may
/// not separate their children, so their rectangles occupy the projection.
fn obstacles(items: &[Item], set: &[usize], containers: &Containers) -> Vec<Rect> {
    let mut counts: HashMap<RuntimeNodeId, usize> = HashMap::new();
    for index in set {
        for ancestor in &items[*index].ancestors {
            *counts.entry(*ancestor).or_default() += 1;
        }
    }
    let frame = set
        .iter()
        .map(|index| items[*index].rect)
        .reduce(Rect::union);
    let Some(frame) = frame else {
        return Vec::new();
    };
    counts
        .into_iter()
        .filter(|(_, count)| *count >= 2 && *count < set.len())
        .filter_map(|(id, _)| containers.get(&id).copied())
        .filter_map(|rect| {
            let clipped = Rect {
                x0: rect.x0.max(frame.x0),
                y0: rect.y0.max(frame.y0),
                x1: rect.x1.min(frame.x1),
                y1: rect.y1.min(frame.y1),
            };
            (clipped.x1 > clipped.x0 && clipped.y1 > clipped.y0).then_some(clipped)
        })
        .collect()
}

fn index_tree<'a>(
    node: &'a SemanticNode,
    parent: Option<RuntimeNodeId>,
    parents: &mut HashMap<RuntimeNodeId, RuntimeNodeId>,
    nodes: &mut HashMap<RuntimeNodeId, &'a SemanticNode>,
) {
    if let Some(parent) = parent {
        parents.insert(node.runtime_id, parent);
    }
    nodes.insert(node.runtime_id, node);
    for child in &node.children {
        index_tree(child, Some(node.runtime_id), parents, nodes);
    }
}

/// Partition item indices along one axis at empty gutters of the binarized
/// projection profile. A small tolerance absorbs anti-aliasing overlaps of a
/// few pixels between adjacent panes.
fn partition(
    items: &[Item],
    set: &[usize],
    blockers: &[Rect],
    axis: Axis,
) -> (Vec<Vec<usize>>, i32) {
    let shrink = |rect: Rect| {
        let (a, b) = rect.interval(axis);
        let tolerance = ((b - a) / 6).min(3);
        (a + tolerance, (b - tolerance).max(a + tolerance + 1))
    };
    let mut spans: Vec<(i32, i32, Option<usize>)> = set
        .iter()
        .map(|index| {
            let (a, b) = shrink(items[*index].rect);
            (a, b, Some(*index))
        })
        .chain(blockers.iter().map(|rect| {
            let (a, b) = shrink(*rect);
            (a, b, None)
        }))
        .collect();
    spans.sort_by_key(|(a, b, index)| (*a, *b, index.is_none()));
    let mut groups: Vec<Vec<usize>> = Vec::new();
    let mut end = i32::MIN;
    let mut widest_gap = 0;
    let mut open = false;
    for (a, b, index) in spans {
        if !open || a >= end {
            if open && groups.last().is_some_and(|group| !group.is_empty()) {
                widest_gap = widest_gap.max(a - end);
            }
            if groups.last().is_none_or(|group| !group.is_empty()) {
                groups.push(Vec::new());
            }
            end = b;
            open = true;
        } else {
            end = end.max(b);
        }
        if let Some(index) = index {
            groups.last_mut().expect("group").push(index);
        }
    }
    groups.retain(|group| !group.is_empty());
    (groups, widest_gap)
}

/// All items share one horizontal band: they read as one visual line.
fn single_line(items: &[Item], set: &[usize], line_height: i32) -> bool {
    let top = set.iter().map(|i| items[*i].rect.y0).max().unwrap_or(0);
    let bottom = set.iter().map(|i| items[*i].rect.y1).min().unwrap_or(0);
    let tallest = set
        .iter()
        .map(|i| items[*i].rect.height())
        .max()
        .unwrap_or(0);
    let band_top = set.iter().map(|i| items[*i].rect.y0).min().unwrap_or(0);
    let band_bottom = set.iter().map(|i| items[*i].rect.y1).max().unwrap_or(0);
    let shared = bottom - top > 0 && tallest <= line_height * 4;
    let compact_band = band_bottom - band_top <= line_height * 2 && set.len() > 1;
    (shared || compact_band) && set.iter().all(|i| !items[*i].tall)
}

fn cut(
    items: &[Item],
    containers: &Containers,
    set: Vec<usize>,
    line_height: i32,
    blocks: &mut Vec<Vec<Vec<usize>>>,
    depth: usize,
) -> CanvasNode {
    if set.len() == 1 || single_line(items, &set, line_height) || depth > 24 {
        return leaf(items, set, line_height, blocks);
    }
    let blockers = obstacles(items, &set, containers);
    let (rows, row_gap) = partition(items, &set, &blockers, Axis::Y);
    let (columns, column_gap) = partition(items, &set, &blockers, Axis::X);
    // Real columns share vertical range; staggered pieces read as rows.
    let columns_aligned = columns.windows(2).all(|pair| {
        let extent = |group: &Vec<usize>| {
            let top = group.iter().map(|i| items[*i].rect.y0).min().unwrap_or(0);
            let bottom = group.iter().map(|i| items[*i].rect.y1).max().unwrap_or(0);
            (top, bottom)
        };
        let (a0, a1) = extent(&pair[0]);
        let (b0, b1) = extent(&pair[1]);
        let overlap = (a1.min(b1) - a0.max(b0)).max(0);
        overlap * 2 >= (a1 - a0).min(b1 - b0)
    });
    let use_rows =
        rows.len() > 1 && (columns.len() <= 1 || !columns_aligned || row_gap >= column_gap);
    if use_rows {
        let children = rows
            .into_iter()
            .map(|group| cut(items, containers, group, line_height, blocks, depth + 1))
            .collect();
        CanvasNode::Rows(children)
    } else if columns.len() > 1 {
        // Narrow siblings that each form one line and sit on one band (a
        // button row split by gutters) are not panes; keep them as one line.
        let children = columns
            .into_iter()
            .map(|group| cut(items, containers, group, line_height, blocks, depth + 1))
            .collect();
        CanvasNode::Columns(children)
    } else {
        // Overlapping evidence cannot be cut; read it as lines.
        leaf(items, set, line_height, blocks)
    }
}

fn leaf(
    items: &[Item],
    mut set: Vec<usize>,
    line_height: i32,
    blocks: &mut Vec<Vec<Vec<usize>>>,
) -> CanvasNode {
    set.sort_by_key(|index| (items[*index].rect.y0, items[*index].rect.x0));
    let mut lines: Vec<(i32, i32, Vec<usize>)> = Vec::new();
    for index in set {
        let rect = items[index].rect;
        let center = (rect.y0 + rect.y1) / 2;
        match lines.iter_mut().find(|(top, bottom, _)| {
            center >= *top
                && center < *bottom
                && !items[index].tall
                && rect.height() <= line_height * 4
        }) {
            Some((top, bottom, line)) => {
                *top = (*top).min(rect.y0);
                *bottom = (*bottom).max(rect.y1).min(*top + line_height * 4);
                line.push(index);
            }
            None => lines.push((rect.y0, rect.y1, vec![index])),
        }
    }
    let lines = lines
        .into_iter()
        .map(|(_, _, mut line)| {
            line.sort_by_key(|index| items[*index].rect.x0);
            line
        })
        .collect();
    blocks.push(lines);
    CanvasNode::Block(blocks.len() - 1)
}

/// Flatten single-child containers and merge consecutive compact row blocks
/// (a search field above its list rows, a caption above its buttons) into one
/// terminal block.
fn simplify(node: CanvasNode) -> CanvasNode {
    match node {
        CanvasNode::Block(_) => node,
        CanvasNode::Rows(children) => {
            let children: Vec<_> = children
                .into_iter()
                .map(simplify)
                .flat_map(|child| match child {
                    CanvasNode::Rows(inner) => inner,
                    other => vec![other],
                })
                .collect();
            if children.len() == 1 {
                children.into_iter().next().expect("one")
            } else {
                CanvasNode::Rows(children)
            }
        }
        CanvasNode::Columns(children) => {
            let children: Vec<_> = children
                .into_iter()
                .map(simplify)
                .flat_map(|child| match child {
                    CanvasNode::Columns(inner) => inner,
                    other => vec![other],
                })
                .collect();
            if children.len() == 1 {
                children.into_iter().next().expect("one")
            } else {
                CanvasNode::Columns(children)
            }
        }
    }
}

/// Merge runs of adjacent leaf blocks inside `Rows` when neither is a tall
/// payload. Operates on composed blocks so merged lines keep their order.
type OwnerFn<'a> =
    dyn Fn(&[SceneElementId], &HashSet<SceneElementId>) -> Option<RuntimeNodeId> + 'a;

pub(crate) fn merge_compact_rows(canvas: &mut SceneCanvas, max_lines: usize, owner: &OwnerFn<'_>) {
    fn visit(
        node: &mut CanvasNode,
        blocks: &mut [CanvasBlock],
        max_lines: usize,
        owner: &OwnerFn<'_>,
    ) {
        match node {
            CanvasNode::Block(_) => {}
            CanvasNode::Columns(children) => {
                for child in children {
                    visit(child, blocks, max_lines, owner);
                }
            }
            CanvasNode::Rows(children) => {
                for child in children.iter_mut() {
                    visit(child, blocks, max_lines, owner);
                }
                // Items directly held by block children of this run.
                let allowed: HashSet<SceneElementId> = children
                    .iter()
                    .filter_map(|child| match child {
                        CanvasNode::Block(index) => Some(*index),
                        _ => None,
                    })
                    .flat_map(|index| blocks[index].lines.iter().flatten().copied())
                    .collect();
                let owners: HashMap<usize, Option<RuntimeNodeId>> = children
                    .iter()
                    .filter_map(|child| match child {
                        CanvasNode::Block(index) => {
                            let ids: Vec<_> =
                                blocks[*index].lines.iter().flatten().copied().collect();
                            Some((*index, owner(&ids, &allowed)))
                        }
                        _ => None,
                    })
                    .collect();
                let mut merged: Vec<CanvasNode> = Vec::new();
                for child in std::mem::take(children) {
                    if let (Some(CanvasNode::Block(previous)), CanvasNode::Block(current)) =
                        (merged.last(), &child)
                    {
                        let (p, c) = (*previous, *current);
                        // `p` may already hold merged lines; its owner is
                        // that of its first member block.
                        let same_owner =
                            owners.get(&p).copied().flatten().is_some_and(|owner| {
                                owners.get(&c).copied().flatten() == Some(owner)
                            });
                        let compatible = !blocks[p].flex
                            && !blocks[c].flex
                            && blocks[p].lines.len() + blocks[c].lines.len() <= max_lines
                            && same_owner;
                        if compatible {
                            let lines = std::mem::take(&mut blocks[c].lines);
                            blocks[p].lines.extend(lines);
                            continue;
                        }
                    }
                    merged.push(child);
                }
                *children = merged;
                if children.len() == 1 {
                    *node = children.pop().expect("one");
                }
            }
        }
    }
    visit(&mut canvas.root, &mut canvas.blocks, max_lines, owner);
}

fn block_title(
    scene: &TuiScene,
    block: &mut CanvasBlock,
    parents: &HashMap<RuntimeNodeId, RuntimeNodeId>,
    nodes: &HashMap<RuntimeNodeId, &SemanticNode>,
) -> Option<String> {
    // A short leading caption line names the block.
    if block.lines.len() > 1
        && block.lines[0].len() == 1
        && let Some(element) = scene.element(block.lines[0][0])
        && let SceneElementKind::Text { text } = &element.kind
    {
        let text = text.trim();
        if !text.is_empty() && text.chars().count() <= 32 {
            let title = text.to_owned();
            block.lines.remove(0);
            return Some(title);
        }
    }
    // Otherwise the nearest named pane-like semantic ancestor.
    let sources: Vec<RuntimeNodeId> = block
        .lines
        .iter()
        .flatten()
        .filter_map(|id| scene.element(*id))
        .filter_map(|element| element.sources.first().copied())
        .collect();
    let first = *sources.first()?;
    let chain = |mut id: RuntimeNodeId| {
        let mut out = vec![id];
        while let Some(parent) = parents.get(&id) {
            out.push(*parent);
            id = *parent;
        }
        out
    };
    let mut common: Vec<RuntimeNodeId> = chain(first);
    for source in &sources[1..] {
        let other: HashSet<_> = chain(*source).into_iter().collect();
        common.retain(|id| other.contains(id));
    }
    let labels: HashSet<&str> = block
        .lines
        .iter()
        .flatten()
        .filter_map(|id| scene.element(*id))
        .map(|element| element.label())
        .collect();
    common
        .iter()
        .take(4)
        .filter_map(|id| nodes.get(id))
        .filter(|node| {
            !matches!(
                node.role,
                SemanticRole::Window | SemanticRole::Application | SemanticRole::Dialog
            ) && (sources.len() > 1 || !node.children.is_empty())
        })
        .filter_map(|node| node.name.as_deref())
        .map(str::trim)
        .find(|name| !name.is_empty() && name.chars().count() <= 40 && !labels.contains(name))
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        runtime::ApplicationGenerationId,
        semantic::{BackendLocator, DebugInfo, Geometry, SemanticAction},
        transcompile::{PresentationStrategy, SceneBinding, SceneElement, SpatialProbeBudget},
        tui::action::{InteractionCapability, UiIntent},
    };

    fn item(id: u64, pane: u64, x: i32, y: i32, w: i32, h: i32) -> Item {
        Item {
            ancestors: vec![RuntimeNodeId::new(pane), RuntimeNodeId::new(1)],
            id: SceneElementId::new(id),
            rect: Rect {
                x0: x,
                y0: y,
                x1: x + w,
                y1: y + h,
            },
            tall: h > 120,
        }
    }

    fn geometry_node(id: u64, role: SemanticRole, name: &str, geometry: Geometry) -> SemanticNode {
        SemanticNode {
            runtime_id: RuntimeNodeId::new(id),
            backend_locator: BackendLocator::new(":1.2", format!("/{id}")),
            index_in_parent: None,
            role,
            name: Some(name.into()),
            description: None,
            value: None,
            text_input_kind: None,
            states: vec![SemanticState::Enabled],
            actions: Vec::new(),
            capabilities: Vec::new(),
            children: Vec::new(),
            truncations: Vec::new(),
            debug: DebugInfo {
                geometry: Some(geometry),
                ..Default::default()
            },
        }
    }

    fn scene_element(
        node: &SemanticNode,
        kind: SceneElementKind,
        operation: Option<(InteractionCapability, UiIntent)>,
    ) -> SceneElement {
        SceneElement {
            id: SceneElementId::new(node.runtime_id.get()),
            kind,
            sources: vec![node.runtime_id],
            binding: operation.map(|(capability, default_intent)| SceneBinding {
                runtime_id: node.runtime_id,
                backend_locator: node.backend_locator.clone(),
                semantic_role: node.role.clone(),
                actions: node.actions.clone(),
                capability,
                default_intent,
            }),
            strategy: PresentationStrategy::DirectWidget,
        }
    }

    #[test]
    fn overlapping_same_label_controls_keep_their_independent_operations() {
        let geometry = |x, y, width, height| Geometry {
            x,
            y,
            width,
            height,
        };
        for owner_height in [24, 120] {
            let mut root =
                geometry_node(1, SemanticRole::Window, "Fixture", geometry(0, 0, 600, 400));
            let mut owner = geometry_node(
                2,
                SemanticRole::Container,
                "Open entry",
                geometry(10, 10, 180, owner_height),
            );
            let mut disclosure = geometry_node(
                3,
                SemanticRole::Button,
                "Open entry",
                geometry(10, 10, 180, 24),
            );
            let caption = geometry_node(
                4,
                SemanticRole::Text,
                "Open entry",
                geometry(10, 10, 180, 24),
            );
            let other = geometry_node(5, SemanticRole::Text, "Other", geometry(250, 170, 100, 24));
            let footer = geometry_node(6, SemanticRole::Text, "Status", geometry(10, 350, 160, 24));
            for (node, name) in [(&mut owner, "Press"), (&mut disclosure, "Expand")] {
                node.actions.push(SemanticAction {
                    index: 0,
                    name: name.into(),
                    description: None,
                    keybinding: None,
                });
            }
            let owner_element = scene_element(
                &owner,
                SceneElementKind::Button {
                    label: "Open entry".into(),
                },
                Some((InteractionCapability::Activate, UiIntent::Activate)),
            );
            let disclosure_element = scene_element(
                &disclosure,
                SceneElementKind::Disclosure {
                    label: "Open entry".into(),
                    expanded: false,
                },
                Some((InteractionCapability::Expand, UiIntent::Expand)),
            );
            let caption_element = scene_element(
                &caption,
                SceneElementKind::Text {
                    text: "Open entry".into(),
                },
                None,
            );
            let caption_id = caption_element.id;
            let footer_element = scene_element(
                &footer,
                SceneElementKind::Text {
                    text: "Status".into(),
                },
                None,
            );
            let other_element = scene_element(
                &other,
                SceneElementKind::Text {
                    text: "Other".into(),
                },
                None,
            );
            owner.children = vec![disclosure, caption];
            root.children = vec![owner, other, footer];
            let evidence = SpatialEvidenceIndex::from_tree(
                &root,
                ApplicationGenerationId(1),
                SpatialProbeBudget::default(),
            );
            let scene = TuiScene::new(
                "Fixture".into(),
                &root,
                vec![
                    owner_element,
                    disclosure_element,
                    caption_element,
                    other_element,
                    footer_element,
                ],
            );
            let canvas = compose(&scene, &root, &evidence).unwrap();
            let operations: Vec<_> = canvas
                .order
                .iter()
                .map(|id| {
                    let binding = scene.element(*id).unwrap().binding.as_ref().unwrap();
                    (
                        binding.runtime_id.get(),
                        binding.default_intent,
                        binding.actions[0].name.as_str(),
                    )
                })
                .collect();
            assert_eq!(
                operations,
                [
                    (2, UiIntent::Activate, "Press"),
                    (3, UiIntent::Expand, "Expand")
                ]
            );
            assert!(
                !canvas
                    .blocks
                    .iter()
                    .flat_map(|block| block.lines.iter().flatten())
                    .any(|id| *id == caption_id)
            );
        }
    }

    /// Header / (sidebar | content+composer | changes) / status, the common
    /// desktop workbench topology, is recovered as rows and columns.
    #[test]
    fn xy_cut_recovers_workbench_topology() {
        // Panes 10/11/12 are side, centre and changes containers. The thin
        // gutter above the composer row must not cut across all three.
        let items = vec![
            item(1, 9, 0, 0, 100, 30),
            item(2, 9, 900, 0, 100, 30),
            item(3, 10, 0, 40, 200, 30),
            item(4, 10, 0, 80, 200, 24),
            item(5, 10, 0, 104, 200, 24),
            item(6, 11, 210, 40, 500, 500),
            item(7, 11, 210, 560, 60, 30),
            item(8, 11, 280, 550, 360, 50),
            item(9, 11, 650, 560, 60, 30),
            item(10, 12, 720, 40, 280, 24),
            item(11, 12, 720, 570, 280, 30),
            item(12, 13, 0, 620, 1000, 20),
        ];
        let rect = |x0, y0, x1, y1| Rect { x0, y0, x1, y1 };
        let containers: Containers = [
            (RuntimeNodeId::new(9), rect(0, 0, 1000, 30)),
            (RuntimeNodeId::new(10), rect(0, 40, 200, 610)),
            (RuntimeNodeId::new(11), rect(210, 40, 710, 610)),
            (RuntimeNodeId::new(12), rect(720, 40, 1000, 610)),
            (RuntimeNodeId::new(13), rect(0, 620, 1000, 640)),
        ]
        .into_iter()
        .collect();
        let mut blocks = Vec::new();
        let root = simplify(cut(
            &items,
            &containers,
            (0..items.len()).collect(),
            30,
            &mut blocks,
            0,
        ));
        let CanvasNode::Rows(rows) = &root else {
            panic!("rows expected: {root:?}");
        };
        assert_eq!(rows.len(), 3, "{root:?}");
        let CanvasNode::Columns(columns) = &rows[1] else {
            panic!("columns expected: {root:?}");
        };
        assert_eq!(columns.len(), 3, "{root:?}");
        // Composer controls stay on one line, in GUI x order.
        let composer = blocks
            .iter()
            .flatten()
            .find(|line| line.contains(&7))
            .expect("composer line");
        assert_eq!(composer, &vec![6, 7, 8]);
    }
}
