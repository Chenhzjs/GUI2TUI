//! Terminal realization of a [`SceneCanvas`].
//!
//! Each canvas block is a rounded box; controls are drawn as small terminal
//! widgets on the same line as their GUI neighbours. Space is assigned from
//! terminal payload (cell widths and line counts). When a block cannot fit it
//! folds into a one-line summary inside its parent; folding never removes a
//! binding and Tab/F6 or a click expands it again because the focused block
//! always has priority.

use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Paragraph, Wrap},
};

use super::{
    InlineViewport, RenderContext, RenderOutput, accent, clipped, edit_buffer_window,
    element_lines_for_width, interaction, secondary, selected_style,
};
use crate::{
    transcompile::{SceneElement, SceneElementId, SceneElementKind},
    tui::{
        action::InteractionCapability,
        canvas::{Align, CanvasNode, SceneCanvas},
        hit_test::{HitInteraction, HitRegion},
    },
};

const GAP: u16 = 2;
const MIN_BLOCK_WIDTH: u16 = 16;
const MAX_SIDE_WIDTH_RATIO: u16 = 3;

fn width_of(text: &str) -> u16 {
    Line::from(text).width().min(usize::from(u16::MAX)) as u16
}

fn border_style(active: bool) -> Style {
    if active {
        Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(Color::DarkGray)
    }
}

/// One drawable control: its text, style and the scene element it binds.
struct Widget {
    id: SceneElementId,
    text: String,
    style: Style,
    /// Prose that may wrap over several rows when alone on its line.
    prose: bool,
    document: bool,
    /// Text input that may grow into spare room on its line.
    stretch: bool,
}

fn unavailable(context: &RenderContext<'_>, element: &SceneElement) -> bool {
    // Qualified complete multi-line text is editable in place (Enter).
    let complete_text = matches!(element.kind, SceneElementKind::Field { .. })
        && element.binding.as_ref().is_some_and(|binding| {
            context
                .scene
                .node_metadata(binding.runtime_id)
                .is_some_and(|meta| {
                    meta.capabilities
                        .contains(&crate::semantic::SemanticCapability::EditComplexText)
                })
        });
    element.is_focusable() && element.capability() == InteractionCapability::None && !complete_text
}

/// The element as displayed: an unnamed control borrows the visible text it
/// sits on (computed by the canvas). Bindings are untouched.
fn displayed(canvas: &SceneCanvas, element: &SceneElement) -> SceneElement {
    let mut shown = element.clone();
    let Some(label) = canvas.labels.get(&element.id) else {
        return shown;
    };
    match &mut shown.kind {
        SceneElementKind::Button { label: l }
        | SceneElementKind::Toggle { label: l, .. }
        | SceneElementKind::Checkbox { label: l, .. }
        | SceneElementKind::Selector { label: l }
        | SceneElementKind::SelectionItem { label: l, .. }
        | SceneElementKind::Disclosure { label: l, .. }
        | SceneElementKind::Field { label: l, .. }
        | SceneElementKind::Value { label: l, .. } => *l = label.clone(),
        SceneElementKind::Command { path } => *path = label.clone(),
        _ => {}
    }
    shown
}

fn widget(context: &RenderContext<'_>, element: &SceneElement, editing: bool) -> Widget {
    let focused = context.focused == Some(element.id);
    let base = if unavailable(context, element) {
        secondary()
    } else {
        Style::default()
    };
    let control = |text: String| (text, base);
    let (text, style, prose) = match &element.kind {
        SceneElementKind::Text { text } => (text.trim().to_owned(), Style::default(), true),
        SceneElementKind::Status { text } => (text.trim().to_owned(), secondary(), true),
        SceneElementKind::Hint { text } => (format!("ⓘ {}", text.trim()), secondary(), true),
        SceneElementKind::Error { text } => (
            format!("✖ {}", text.trim()),
            Style::default().add_modifier(Modifier::BOLD),
            true,
        ),
        SceneElementKind::Group { label } => (
            label.trim().to_owned(),
            Style::default().add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
            false,
        ),
        SceneElementKind::Button { label } => {
            let (t, s) = control(format!("[ {} ]", label.trim()));
            (t, s, false)
        }
        SceneElementKind::Toggle { label, pressed } => {
            let (t, s) = control(format!(
                "[{}] {}",
                if *pressed { "●" } else { " " },
                label.trim()
            ));
            (t, s, false)
        }
        SceneElementKind::Checkbox { label, checked } => {
            let (t, s) = control(format!(
                "[{}] {}",
                if *checked { "x" } else { " " },
                label.trim()
            ));
            (t, s, false)
        }
        SceneElementKind::Field { label, display, .. } => {
            let label = label.trim();
            let value = if editing {
                context
                    .edit_session
                    .map(|session| edit_buffer_window(session, 40))
                    .unwrap_or_default()
            } else if display.trim().is_empty() || display.trim() == "[empty]" {
                "            ".to_owned()
            } else {
                display.replace(['\n', '\r'], " ⏎ ")
            };
            let prefix = if label.is_empty() {
                String::new()
            } else {
                format!("{label} ")
            };
            let text = format!("{prefix}▕{value}▏");
            let style = if editing {
                accent().add_modifier(Modifier::UNDERLINED)
            } else {
                base
            };
            (text, style, false)
        }
        SceneElementKind::Selector { label } => {
            let (t, s) = control(format!("[{} ▾]", label.trim()));
            (t, s, false)
        }
        SceneElementKind::Value { label, display } => {
            let (t, s) = control(format!("{} ◂ {} ▸", label.trim(), display.trim()));
            (t, s, false)
        }
        SceneElementKind::SelectionItem { label, selected } => {
            let (t, s) = control(format!(
                "{} {}",
                if *selected { "●" } else { "○" },
                label.trim()
            ));
            (
                t,
                if *selected {
                    s.add_modifier(Modifier::BOLD)
                } else {
                    s
                },
                false,
            )
        }
        SceneElementKind::Disclosure { label, expanded } => {
            let (t, s) = control(format!(
                "{} {}",
                if *expanded { "▾" } else { "▸" },
                label.trim()
            ));
            (t, s, false)
        }
        SceneElementKind::Command { path } => {
            let (t, s) = control(format!("› {}", path.trim()));
            (t, s, false)
        }
        SceneElementKind::OpaqueContent { label, .. } => {
            (format!("▦ {} (graphic)", label.trim()), secondary(), true)
        }
        SceneElementKind::DocumentSummary { title, .. } => {
            (format!("▤ {}", title.trim()), base, false)
        }
        SceneElementKind::CommandHeader { label } | SceneElementKind::Unsupported { label } => {
            (label.trim().to_owned(), secondary(), true)
        }
    };
    let style = if focused { selected_style() } else { style };
    Widget {
        id: element.id,
        text,
        style,
        prose,
        document: matches!(element.kind, SceneElementKind::DocumentSummary { .. }),
        stretch: matches!(element.kind, SceneElementKind::Field { .. }) && !editing,
    }
}

/// A row of positioned widgets inside a block's inner area.
struct Placed {
    x: u16,
    text: String,
    style: Style,
    id: SceneElementId,
    stretch: bool,
}

#[derive(Default)]
struct Flow {
    rows: Vec<Vec<Placed>>,
    /// Row of the focused element, if the block holds it.
    focus_row: Option<usize>,
    /// The block hosts the inline document viewport after `rows`.
    document: Option<SceneElementId>,
    /// Focus is on an element presented through the hosted document (the
    /// same accessible object exposed as a field as well as content).
    document_focused: bool,
    /// Row index at which the document viewport sits; rows from here on are
    /// drawn below it, at the bottom of the block.
    document_at: usize,
}

fn editing(context: &RenderContext<'_>, element: &SceneElement) -> bool {
    context.edit_session.is_some_and(|session| {
        !session.range_parameter
            && !session.value_parameter
            && element
                .binding
                .as_ref()
                .is_some_and(|binding| binding.runtime_id == session.target)
    })
}

fn flow(
    context: &RenderContext<'_>,
    canvas: &SceneCanvas,
    lines: &[Vec<SceneElementId>],
    width: u16,
) -> Flow {
    let mut out = Flow::default();
    let width = width.max(1);
    // The hosted document and every element that exposes only its object.
    let document_sources: Vec<_> = if context.inline_content.is_some() {
        lines
            .iter()
            .flatten()
            .filter_map(|id| context.scene.element(*id))
            .find(|element| hosts_inline(context, element))
            .map(|element| element.sources.clone())
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let only_caption = lines.iter().flatten().count() == 1
        && lines
            .iter()
            .flatten()
            .filter_map(|id| context.scene.element(*id))
            .all(|element| matches!(element.kind, SceneElementKind::Group { .. }));
    if only_caption {
        out.rows.push(vec![Placed {
            x: 0,
            text: clipped("no items exposed", width),
            style: secondary(),
            id: lines[0][0],
            stretch: false,
        }]);
        return out;
    }
    for line in lines {
        let widgets: Vec<Widget> = line
            .iter()
            .filter_map(|id| context.scene.element(*id))
            .filter(|element| {
                let alias = !document_sources.is_empty()
                    && !matches!(element.kind, SceneElementKind::DocumentSummary { .. })
                    && !element.sources.is_empty()
                    && element.sources.iter().all(|s| document_sources.contains(s));
                if alias && context.focused == Some(element.id) {
                    out.document_focused = true;
                }
                !alias
            })
            .map(|element| {
                widget(
                    context,
                    &displayed(canvas, element),
                    editing(context, element),
                )
            })
            .collect();
        if widgets.is_empty() {
            continue;
        }
        // A document hosts the inline preview; it is laid out separately.
        if widgets.len() == 1
            && widgets[0].document
            && context
                .scene
                .element(widgets[0].id)
                .is_some_and(|element| hosts_inline(context, element))
        {
            if out.document.is_none() {
                out.document = Some(widgets[0].id);
                out.document_at = out.rows.len();
                if context.focused == Some(widgets[0].id) {
                    out.focus_row = Some(out.rows.len());
                }
                continue;
            }
        }
        let mut widgets = widgets;
        shrink_inputs_to_fit(&mut widgets, width);
        let mut row: Vec<Placed> = Vec::new();
        let mut x = 0_u16;
        let alone = widgets.len() == 1;
        let rows_before = out.rows.len();
        let aligned: Vec<Option<Align>> = widgets
            .iter()
            .map(|widget| canvas.align.get(&widget.id).copied())
            .collect();
        for widget in widgets {
            let w = width_of(&widget.text);
            if widget.prose && alone && w > width {
                for piece in wrap_words(&widget.text, width) {
                    out.rows.push(vec![Placed {
                        x: 0,
                        text: piece,
                        style: widget.style,
                        id: widget.id,
                        stretch: false,
                    }]);
                }
                continue;
            }
            if x > 0 && x.saturating_add(w) > width {
                out.rows.push(std::mem::take(&mut row));
                x = 0;
            }
            let text = clipped(&widget.text, width.saturating_sub(x));
            let used = width_of(&text);
            if context.focused == Some(widget.id) {
                out.focus_row = Some(out.rows.len());
            }
            row.push(Placed {
                x,
                text,
                style: widget.style,
                id: widget.id,
                stretch: widget.stretch,
            });
            x = x.saturating_add(used).saturating_add(GAP);
        }
        if !row.is_empty() {
            // Keep the GUI's leading / centred / trailing clusters apart when
            // the whole line fits on one terminal row.
            if out.rows.len() == rows_before && aligned.iter().any(Option::is_some) {
                align_row(&mut row, &aligned, width);
            } else {
                stretch_inputs(&mut row, width);
            }
            out.rows.push(row);
        }
    }
    out
}

/// When a GUI line overflows, shrink its text inputs (never below a usable
/// minimum) so the line's buttons stay beside the input they act on.
fn shrink_inputs_to_fit(widgets: &mut [Widget], width: u16) {
    let total: u16 = widgets.iter().map(|w| width_of(&w.text)).sum::<u16>()
        + GAP * widgets.len().saturating_sub(1) as u16;
    let mut excess = total.saturating_sub(width);
    for widget in widgets
        .iter_mut()
        .filter(|w| w.stretch && w.text.ends_with('▏'))
    {
        if excess == 0 {
            break;
        }
        let current = width_of(&widget.text);
        let floor = widget
            .text
            .find('▕')
            .map_or(0, |at| width_of(&widget.text[..at]))
            + 10;
        let target = current.saturating_sub(excess).max(floor);
        if target < current {
            let mut body = widget.text.clone();
            body.pop();
            widget.text = format!("{}▏", clipped(&body, target - 1));
            excess = excess.saturating_sub(current - width_of(&widget.text));
        }
    }
}

/// Grow the first text input of a row into the row's spare cells, keeping
/// later controls in order after it (a GUI entry that expands in its box).
fn stretch_inputs(row: &mut [Placed], width: u16) {
    let Some(last) = row.last() else {
        return;
    };
    let used = last.x + width_of(&last.text);
    let spare = width.saturating_sub(used).min(48);
    let Some(index) = row.iter().position(|placed| placed.stretch) else {
        return;
    };
    if spare == 0 || !row[index].text.ends_with('▏') {
        return;
    }
    let mut text = row[index].text.clone();
    text.pop();
    text.push_str(&" ".repeat(usize::from(spare)));
    text.push('▏');
    row[index].text = text;
    for placed in row.iter_mut().skip(index + 1) {
        placed.x += spare;
    }
}

fn align_row(row: &mut [Placed], aligned: &[Option<Align>], width: u16) {
    if row.len() != aligned.len() {
        return;
    }
    let span = |filter: &dyn Fn(Option<Align>) -> bool| -> u16 {
        let widths: Vec<u16> = row
            .iter()
            .zip(aligned)
            .filter(|(_, a)| filter(**a))
            .map(|(p, _)| width_of(&p.text))
            .collect();
        widths.iter().sum::<u16>() + GAP * widths.len().saturating_sub(1) as u16
    };
    let left = span(&|a| a.is_none());
    let center = span(&|a| a == Some(Align::Center));
    let right = span(&|a| a == Some(Align::Right));
    if left + center + right + GAP * 2 > width {
        return;
    }
    let mut center_x = width.saturating_sub(center) / 2;
    if center_x < left + GAP || center_x + center + GAP > width - right {
        center_x = left + if left > 0 { GAP } else { 0 };
    }
    let mut right_x = width - right;
    let mut x_center = center_x;
    for (placed, a) in row.iter_mut().zip(aligned) {
        match a {
            Some(Align::Center) => {
                placed.x = x_center;
                x_center += width_of(&placed.text) + GAP;
            }
            Some(Align::Right) => {
                placed.x = right_x;
                right_x += width_of(&placed.text) + GAP;
            }
            None => {}
        }
    }
}

/// The document whose content root is the current inline preview.
fn hosts_inline(context: &RenderContext<'_>, element: &SceneElement) -> bool {
    matches!(element.kind, SceneElementKind::DocumentSummary { .. })
        && context.inline_content.as_ref().is_some_and(|inline| {
            inline
                .root
                .is_some_and(|root| element.sources.contains(&root))
        })
}

fn wrap_words(text: &str, width: u16) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current = String::new();
    for word in text.split_whitespace() {
        let candidate = if current.is_empty() {
            word.to_owned()
        } else {
            format!("{current} {word}")
        };
        if width_of(&candidate) > width && !current.is_empty() {
            lines.push(std::mem::take(&mut current));
            current = clipped(word, width);
        } else {
            current = clipped(&candidate, width);
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }
    lines
}

/// Natural single-row width of a block's widest line, plus borders.
fn natural_width(
    context: &RenderContext<'_>,
    canvas: &SceneCanvas,
    lines: &[Vec<SceneElementId>],
) -> u16 {
    lines
        .iter()
        .map(|line| {
            let widths: Vec<u16> = line
                .iter()
                .filter_map(|id| context.scene.element(*id))
                .map(|element| width_of(&widget(context, &displayed(canvas, element), false).text))
                .collect();
            widths.iter().sum::<u16>() + GAP * widths.len().saturating_sub(1) as u16
        })
        .max()
        .unwrap_or(0)
        .saturating_add(2)
}

struct Measure {
    min_w: u16,
    nat_w: u16,
    flex: bool,
    focus: bool,
    focusables: usize,
}

struct Canvas<'c, 'a> {
    canvas: &'c SceneCanvas,
    context: &'c RenderContext<'a>,
}

impl Canvas<'_, '_> {
    fn block_has_focus(&self, index: usize) -> bool {
        self.context.focused.is_some_and(|id| {
            self.canvas.blocks[index]
                .lines
                .iter()
                .any(|line| line.contains(&id))
        })
    }

    fn measure(&self, node: &CanvasNode) -> Measure {
        match node {
            CanvasNode::Block(index) => {
                let block = &self.canvas.blocks[*index];
                let nat =
                    natural_width(self.context, self.canvas, &block.lines).max(MIN_BLOCK_WIDTH);
                Measure {
                    min_w: nat.min(if block.payload {
                        24
                    } else {
                        MIN_BLOCK_WIDTH + 2
                    }),
                    nat_w: nat,
                    flex: block.payload,
                    focus: self.block_has_focus(*index),
                    focusables: block
                        .lines
                        .iter()
                        .flatten()
                        .filter(|id| {
                            self.context
                                .scene
                                .element(**id)
                                .is_some_and(|element| element.is_focusable())
                        })
                        .count(),
                }
            }
            CanvasNode::Rows(children) => {
                let m: Vec<_> = children.iter().map(|child| self.measure(child)).collect();
                Measure {
                    min_w: m.iter().map(|m| m.min_w).max().unwrap_or(0),
                    nat_w: m.iter().map(|m| m.nat_w).max().unwrap_or(0),
                    flex: m.iter().any(|m| m.flex),
                    focus: m.iter().any(|m| m.focus),
                    focusables: m.iter().map(|m| m.focusables).sum(),
                }
            }
            CanvasNode::Columns(children) => {
                let m: Vec<_> = children.iter().map(|child| self.measure(child)).collect();
                Measure {
                    min_w: m.iter().map(|m| m.min_w).sum(),
                    nat_w: m.iter().map(|m| m.nat_w).sum(),
                    flex: m.iter().any(|m| m.flex),
                    focus: m.iter().any(|m| m.focus),
                    focusables: m.iter().map(|m| m.focusables).sum(),
                }
            }
        }
    }

    /// Column widths; `None` folds a column into the parent's strip.
    fn column_widths(&self, children: &[CanvasNode], width: u16) -> Vec<Option<u16>> {
        let measures: Vec<_> = children.iter().map(|child| self.measure(child)).collect();
        let mut visible: Vec<bool> = vec![true; children.len()];
        let total_min = |visible: &[bool]| -> u16 {
            measures
                .iter()
                .zip(visible)
                .filter(|(_, v)| **v)
                .map(|(m, _)| m.min_w)
                .sum()
        };
        while total_min(&visible) > width && visible.iter().filter(|v| **v).count() > 1 {
            // Fold the least important visible column: never the focused one,
            // payload (flex) last, then fewer controls first.
            let victim = measures
                .iter()
                .enumerate()
                .filter(|(i, _)| visible[*i])
                .min_by_key(|(i, m)| (m.focus, m.flex, m.focusables, std::cmp::Reverse(*i)))
                .map(|(i, _)| i);
            match victim {
                Some(i) => visible[i] = false,
                None => break,
            }
        }
        let mut widths: Vec<u16> = measures
            .iter()
            .zip(&visible)
            .map(|(m, v)| if *v { m.min_w.min(width) } else { 0 })
            .collect();
        let mut remaining = width.saturating_sub(widths.iter().sum());
        let side_cap = (width / MAX_SIDE_WIDTH_RATIO).max(MIN_BLOCK_WIDTH);
        let any_flex = measures.iter().zip(&visible).any(|(m, v)| *v && m.flex);
        // Payload columns keep the larger share of the row; supporting
        // columns grow toward their natural width only inside the rest.
        let flex_now: u16 = (0..children.len())
            .filter(|i| visible[*i] && measures[*i].flex)
            .map(|i| widths[i])
            .sum();
        let flex_reserve = if any_flex {
            (width * 55 / 100).saturating_sub(flex_now)
        } else {
            0
        };
        let mut side_budget = remaining.saturating_sub(flex_reserve);
        // Supporting columns grow to their natural width (bounded), payload
        // columns take what remains.
        for (i, m) in measures.iter().enumerate() {
            if !visible[i] || (any_flex && m.flex) {
                continue;
            }
            let target = m.nat_w.min(side_cap).max(widths[i]);
            let add = target.saturating_sub(widths[i]).min(side_budget);
            widths[i] += add;
            remaining -= add;
            side_budget -= add;
        }
        let receivers: Vec<usize> = (0..children.len())
            .filter(|i| visible[*i] && (!any_flex || measures[*i].flex))
            .collect();
        if !receivers.is_empty() {
            let share = remaining / receivers.len() as u16;
            let mut extra = remaining % receivers.len() as u16;
            for i in receivers {
                widths[i] += share + u16::from(extra > 0);
                extra = extra.saturating_sub(1);
            }
        }
        widths
            .into_iter()
            .zip(visible)
            .map(|(w, v)| v.then_some(w))
            .collect()
    }

    /// Natural and minimum height of a node at a given width.
    fn heights(&self, node: &CanvasNode, width: u16, bar: bool) -> (u16, u16, bool) {
        match node {
            CanvasNode::Block(index) => {
                let block = &self.canvas.blocks[*index];
                let chrome = if bar { 0 } else { 2 };
                let inner = width.saturating_sub(if bar { 0 } else { 2 });
                let flow = flow(self.context, self.canvas, &block.lines, inner);
                let rows = flow.rows.len() as u16;
                let document = flow.document.is_some();
                let natural = rows + chrome + if document { 12 } else { 0 };
                let minimum = rows.min(if block.flex { 3 } else { 1 }).max(1) + chrome;
                (natural, minimum, block.flex || document)
            }
            CanvasNode::Rows(children) => children.iter().fold((0, 0, false), |acc, child| {
                let (n, m, f) = self.heights(child, width, false);
                (acc.0 + n, acc.1 + m, acc.2 || f)
            }),
            CanvasNode::Columns(children) => {
                let widths = self.column_widths(children, width);
                children
                    .iter()
                    .zip(widths)
                    .filter_map(|(child, w)| w.map(|w| self.heights(child, w, false)))
                    .fold((0, 0, false), |acc, (n, m, f)| {
                        (acc.0.max(n), acc.1.max(m), acc.2 || f)
                    })
            }
        }
    }

    fn title(&self, node: &CanvasNode) -> String {
        match node {
            CanvasNode::Block(index) => {
                let block = &self.canvas.blocks[*index];
                block.title.clone().unwrap_or_else(|| {
                    block
                        .lines
                        .iter()
                        .flatten()
                        .filter_map(|id| self.context.scene.element(*id))
                        .find(|element| element.is_focusable())
                        .map(|element| element.label().trim().to_owned())
                        .unwrap_or_else(|| "Panel".to_owned())
                })
            }
            CanvasNode::Rows(children) | CanvasNode::Columns(children) => children
                .first()
                .map(|child| self.title(child))
                .unwrap_or_default(),
        }
    }

    fn first_focusable(&self, node: &CanvasNode) -> Option<SceneElementId> {
        match node {
            CanvasNode::Block(index) => self.canvas.blocks[*index]
                .lines
                .iter()
                .flatten()
                .copied()
                .find(|id| {
                    self.context
                        .scene
                        .element(*id)
                        .is_some_and(|element| element.is_focusable())
                }),
            CanvasNode::Rows(children) | CanvasNode::Columns(children) => children
                .iter()
                .find_map(|child| self.first_focusable(child)),
        }
    }

    fn folded_label(&self, node: &CanvasNode) -> String {
        let m = self.measure(node);
        format!("▸ {} · {}", clipped(&self.title(node), 24), m.focusables)
    }

    fn render(
        &self,
        frame: &mut Frame<'_>,
        area: Rect,
        node: &CanvasNode,
        output: &mut RenderOutput,
        top_level: bool,
    ) {
        if area.width < 4 || area.height == 0 {
            return;
        }
        match node {
            CanvasNode::Block(index) => {
                // A lone compact block hugs its content instead of the screen.
                let area = if top_level && !self.canvas.blocks[*index].flex {
                    let (natural, _, _) = self.heights(node, area.width, false);
                    Rect::new(area.x, area.y, area.width, natural.min(area.height))
                } else {
                    area
                };
                self.render_block(frame, area, *index, output, false);
            }
            CanvasNode::Columns(children) => {
                let widths = self.column_widths(children, area.width);
                let folded: Vec<&CanvasNode> = children
                    .iter()
                    .zip(&widths)
                    .filter(|(_, w)| w.is_none())
                    .map(|(child, _)| child)
                    .collect();
                let mut body = area;
                if !folded.is_empty() && area.height > 2 {
                    let strip = Rect::new(area.x, area.y, area.width, 1);
                    self.render_folded_strip(frame, strip, &folded, output);
                    body = Rect::new(area.x, area.y + 1, area.width, area.height - 1);
                }
                let mut x = body.x;
                for (child, width) in children.iter().zip(widths) {
                    let Some(width) = width else {
                        continue;
                    };
                    let width = width.min(body.right().saturating_sub(x));
                    self.render(
                        frame,
                        Rect::new(x, body.y, width, body.height),
                        child,
                        output,
                        false,
                    );
                    x = x.saturating_add(width);
                }
            }
            CanvasNode::Rows(children) => {
                self.render_rows(frame, area, children, output, top_level);
            }
        }
    }

    fn render_rows(
        &self,
        frame: &mut Frame<'_>,
        area: Rect,
        children: &[CanvasNode],
        output: &mut RenderOutput,
        top_level: bool,
    ) {
        let count = children.len();
        // Compact edge blocks of the top level read as bars (no frame), the
        // way a GUI header or status bar does.
        // A bar never hides content: only blocks that fit in a few rows
        // qualify (three, or a sixth of a tall terminal).
        let bar_rows = usize::from((area.height / 6).max(3));
        let bar = |i: usize, child: &CanvasNode| {
            top_level
                && (i == 0 || i + 1 == count)
                && matches!(child, CanvasNode::Block(b) if !self.canvas.blocks[*b].flex
                    && flow(self.context, self.canvas, &self.canvas.blocks[*b].lines, area.width)
                        .rows
                        .len()
                        <= bar_rows)
        };
        let mut sizes: Vec<(u16, u16, bool)> = children
            .iter()
            .enumerate()
            .map(|(i, child)| self.heights(child, area.width, bar(i, child)))
            .collect();
        // Bars keep their rows; they are never shrunk below their content.
        for (i, child) in children.iter().enumerate() {
            if bar(i, child) {
                sizes[i].1 = sizes[i].0;
            }
        }
        let focus: Vec<bool> = children
            .iter()
            .map(|child| self.measure(child).focus)
            .collect();
        // Payload rows start from a fair share of the height so supporting
        // rows scroll before the content they support disappears.
        let flex_count = sizes.iter().filter(|(_, _, flex)| *flex).count().max(1) as u16;
        let flex_share = area.height * 45 / 100 / flex_count;
        let mut heights: Vec<Option<u16>> = sizes
            .iter()
            .map(|(natural, minimum, flex)| {
                Some(if *flex {
                    flex_share.min(*natural).max(*minimum)
                } else {
                    *natural
                })
            })
            .collect();
        let used =
            |heights: &[Option<u16>]| -> u16 { heights.iter().map(|h| h.map_or(1, |h| h)).sum() };
        // Shrink supporting rows toward their minimum, tallest first.
        while used(&heights) > area.height {
            let candidate = (0..count)
                .filter(|i| heights[*i].is_some_and(|h| h > sizes[*i].1) && !focus[*i])
                .max_by_key(|i| heights[*i].unwrap_or(0));
            match candidate {
                Some(i) => heights[i] = heights[i].map(|h| h - 1),
                None => break,
            }
        }
        // Fold rows into one-line summaries, least important first.
        while used(&heights) > area.height {
            let candidate = (0..count)
                .filter(|i| heights[*i].is_some() && !focus[*i])
                .min_by_key(|i| (sizes[*i].2, self.measure(&children[*i]).focusables));
            match candidate {
                Some(i) => heights[i] = None,
                None => break,
            }
        }
        // Spare rows go to payload rows, else to the natural demand.
        let mut spare = area.height.saturating_sub(used(&heights));
        let flex: Vec<usize> = (0..count)
            .filter(|i| sizes[*i].2 && heights[*i].is_some())
            .collect();
        if !flex.is_empty() {
            // First satisfy natural demand of payload rows, then share.
            let share = spare / flex.len() as u16;
            let mut extra = spare % flex.len() as u16;
            for i in &flex {
                let add = share + u16::from(extra > 0);
                extra = extra.saturating_sub(1);
                heights[*i] = heights[*i].map(|h| h + add);
            }
            spare = 0;
        }
        let _ = spare;
        let mut y = area.y;
        for (i, child) in children.iter().enumerate() {
            let remaining = area.bottom().saturating_sub(y);
            if remaining == 0 {
                break;
            }
            match heights[i] {
                Some(h) => {
                    let h = h.min(remaining);
                    let rect = Rect::new(area.x, y, area.width, h);
                    if bar(i, child) {
                        if let CanvasNode::Block(index) = child {
                            self.render_block(frame, rect, *index, output, true);
                        }
                    } else {
                        self.render(frame, rect, child, output, false);
                    }
                    y += h;
                }
                None => {
                    let rect = Rect::new(area.x, y, area.width, 1);
                    self.render_folded_strip(frame, rect, &[child], output);
                    y += 1;
                }
            }
        }
    }

    fn render_folded_strip(
        &self,
        frame: &mut Frame<'_>,
        area: Rect,
        folded: &[&CanvasNode],
        output: &mut RenderOutput,
    ) {
        let mut x = area.x;
        for node in folded {
            let label = self.folded_label(node);
            let available = area.right().saturating_sub(x);
            if available < 6 {
                break;
            }
            let label = clipped(&label, available);
            let width = width_of(&label);
            frame.render_widget(
                Paragraph::new(label).style(secondary()),
                Rect::new(x, area.y, width, 1),
            );
            if let Some(target) = self.first_focusable(node) {
                output.hit_regions.push(HitRegion {
                    scene_id: target,
                    rect: Rect::new(x, area.y, width, 1),
                    interaction: HitInteraction::Focus,
                });
            }
            x = x.saturating_add(width).saturating_add(3);
        }
    }

    fn render_block(
        &self,
        frame: &mut Frame<'_>,
        area: Rect,
        index: usize,
        output: &mut RenderOutput,
        bar: bool,
    ) {
        let block = &self.canvas.blocks[index];
        let active = self.block_has_focus(index);
        let inner = if bar {
            area
        } else {
            let mut frame_block = Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(border_style(active));
            if let Some(title) = &block.title {
                frame_block = frame_block.title(Span::styled(
                    format!(" {} ", clipped(title, area.width.saturating_sub(6))),
                    if active { accent() } else { Style::default() },
                ));
            }
            let inner = frame_block.inner(area);
            frame.render_widget(frame_block, area);
            inner
        };
        if inner.width == 0 || inner.height == 0 {
            return;
        }
        let mut lines = block.lines.clone();
        // A bar shows its caption inline instead of a frame title.
        let caption = if bar { block.title.clone() } else { None };
        let content_width = match &caption {
            Some(caption) => inner.width.saturating_sub(width_of(caption) + 3),
            None => inner.width,
        };
        let flow = flow(self.context, self.canvas, &lines, content_width);
        lines.clear();
        let x0 = match &caption {
            Some(caption) => {
                let text = format!("{caption} ›");
                frame.render_widget(
                    Paragraph::new(text.clone()).style(secondary()),
                    Rect::new(inner.x, inner.y, width_of(&text).min(inner.width), 1),
                );
                inner.x + width_of(caption) + 3
            }
            None => inner.x,
        };
        let document_rows = if flow.document.is_some() {
            inner
                .height
                .saturating_sub(flow.rows.len() as u16)
                .max(inner.height.min(3))
        } else {
            0
        };
        // Rows after the document line hug the bottom edge (a composer under
        // a conversation); rows before it stay on top.
        let tail_rows = if flow.document.is_some() {
            (flow.rows.len() - flow.document_at.min(flow.rows.len())) as u16
        } else {
            0
        };
        let row_capacity = inner.height.saturating_sub(document_rows);
        let rows = flow.rows.len() as u16;
        let offset = match flow.focus_row {
            Some(row) if row as u16 >= row_capacity && flow.document.is_none() => {
                (row as u16 + 1).saturating_sub(row_capacity)
            }
            _ => 0,
        }
        .min(rows.saturating_sub(row_capacity));
        for (r, row) in flow
            .rows
            .iter()
            .skip(usize::from(offset))
            .take(usize::from(row_capacity))
            .enumerate()
        {
            let r = r as u16;
            let head = (flow.document_at as u16).min(row_capacity);
            let y = if flow.document.is_some() && r >= head {
                // Tail rows: bottom-aligned below the document viewport.
                inner.bottom().saturating_sub(tail_rows.min(row_capacity)) + (r - head)
            } else {
                inner.y + r
            };
            for placed in row {
                let x = x0 + placed.x;
                let width = width_of(&placed.text).min(inner.right().saturating_sub(x));
                if width == 0 {
                    continue;
                }
                let rect = Rect::new(x, y, width, 1);
                frame.render_widget(
                    Paragraph::new(placed.text.clone()).style(placed.style),
                    rect,
                );
                if let Some(element) = self.context.scene.element(placed.id)
                    && let Some(interaction) = interaction(element)
                {
                    output.hit_regions.push(HitRegion {
                        scene_id: placed.id,
                        rect,
                        interaction,
                    });
                }
            }
        }
        // Overflow marker in the frame, never covering a control.
        let hidden_after = rows.saturating_sub(offset).saturating_sub(row_capacity);
        if !bar && (hidden_after > 0 || offset > 0) && area.width > 14 {
            let marker = match (offset > 0, hidden_after > 0) {
                (true, true) => format!(" ↑{offset} ↓{hidden_after} "),
                (true, false) => format!(" ↑{offset} "),
                _ => format!(" ↓{hidden_after} more "),
            };
            let w = width_of(&marker);
            frame.render_widget(
                Paragraph::new(marker).style(border_style(active)),
                Rect::new(area.right().saturating_sub(w + 2), area.bottom() - 1, w, 1),
            );
        }
        if let Some(document) = flow.document {
            let head = (flow.document_at as u16).min(row_capacity);
            let tail = tail_rows.min(row_capacity.saturating_sub(head));
            let doc_area = Rect::new(
                inner.x,
                inner.y + head,
                inner.width,
                inner.height.saturating_sub(head + tail),
            );
            self.render_document(frame, doc_area, document, flow.document_focused, output);
        }
    }

    fn render_document(
        &self,
        frame: &mut Frame<'_>,
        area: Rect,
        element_id: SceneElementId,
        alias_focused: bool,
        output: &mut RenderOutput,
    ) {
        if area.height == 0 {
            return;
        }
        let Some(element) = self.context.scene.element(element_id) else {
            return;
        };
        let focused = self.context.focused == Some(element_id) || alias_focused;
        let Some(inline) = self.context.inline_content.as_ref() else {
            let lines = element_lines_for_width(
                element,
                focused,
                self.context.edit_session,
                area.width,
                self.context.external_text_handler_available,
            );
            frame.render_widget(
                Paragraph::new(lines.join("\n")).wrap(Wrap { trim: true }),
                area,
            );
            return;
        };
        let header = Line::from(vec![
            Span::styled(
                format!(
                    "▤ {}",
                    clipped(
                        &inline.title,
                        area.width
                            .saturating_sub(if inline.partial { 30 } else { 20 })
                    )
                ),
                if focused { selected_style() } else { accent() },
            ),
            Span::styled(
                if inline.partial {
                    "  · partial · Enter Reader"
                } else {
                    "  · Enter Reader"
                },
                secondary(),
            ),
        ]);
        frame.render_widget(
            Paragraph::new(header),
            Rect::new(area.x, area.y, area.width, 1),
        );
        if let Some(hit) = interaction(element) {
            output.hit_regions.push(HitRegion {
                scene_id: element_id,
                rect: Rect::new(area.x, area.y, area.width, 1),
                interaction: hit,
            });
        }
        let body = Rect::new(
            area.x,
            area.y + 1,
            area.width,
            area.height.saturating_sub(1),
        );
        if body.height == 0 {
            return;
        }
        // The canvas header already names the Reader action.
        let skip = usize::from(
            inline
                .lines
                .first()
                .is_some_and(|line| line.contains("· Enter: Reader")),
        );
        let paragraph = Paragraph::new(inline.lines[skip..].join("\n")).wrap(Wrap { trim: true });
        let content_height = u16::try_from(paragraph.line_count(body.width)).unwrap_or(u16::MAX);
        let offset = inline
            .scroll_offset
            .min(content_height.saturating_sub(body.height));
        output.inline_viewport = Some(InlineViewport {
            root: inline.root,
            offset,
            content_height,
            height: body.height,
        });
        frame.render_widget(paragraph.scroll((offset, 0)), body);
    }
}

/// Render the canvas into `area`. Returns `true` when an active local edit
/// session was drawn inline at its field.
pub(super) fn render_canvas(
    frame: &mut Frame<'_>,
    area: Rect,
    context: &RenderContext<'_>,
    canvas: &SceneCanvas,
    output: &mut RenderOutput,
) -> bool {
    let view = Canvas { canvas, context };
    view.render(frame, area, &canvas.root, output, true);
    context.edit_session.is_some_and(|session| {
        output.hit_regions.iter().any(|hit| {
            context
                .scene
                .element(hit.scene_id)
                .is_some_and(|element| editing(context, element))
        }) && !session.range_parameter
            && !session.value_parameter
    })
}
