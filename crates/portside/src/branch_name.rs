//! A branch name on one line, shortened if it has to be.

use std::iter;
use std::ops::Range;

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, AvailableSpace, Bounds, Element, ElementId, GlobalElementId, HighlightStyle, InspectorElementId,
    LayoutId, Pixels, SharedString, Style, StyledText, TestSupportExt as _, TextStyle, Window, div, px, relative, rems,
};

use crate::ui;

const ELLIPSIS: &str = "…";

/// Shows as much of a name as fits. If something has to be left out, the start,
/// the end and any `matches` stay, because similar names often differ at the end
/// only. The whole name is then in a tooltip.
pub struct BranchName {
    id: &'static str,
    name: SharedString,
    size: Option<Pixels>,
    matches: Vec<Range<usize>>,
}

impl BranchName {
    pub fn new(id: &'static str, name: impl Into<SharedString>) -> Self {
        Self {
            id,
            name: name.into(),
            size: None,
            matches: Vec::new(),
        }
    }

    /// The size of the text. Without it, the name is as large as the text around it.
    pub fn text_size(mut self, size: Pixels) -> Self {
        self.size = Some(size);
        self
    }

    /// The parts to highlight, sorted and without overlaps.
    pub fn matches(mut self, matches: Vec<Range<usize>>) -> Self {
        self.matches = matches;
        self
    }

    fn text_style(&self, window: &Window, cx: &App) -> TextStyle {
        let mut style = window.text_style();
        style.font_family = cx.theme().mono_font_family.clone();
        if let Some(size) = self.size {
            style.font_size = size.into();
        }
        style
    }
}

/// The parts of `text` to leave out, so that the rest fits into `width`.
fn parts_to_leave_out(
    text: &SharedString,
    matches: &[Range<usize>],
    width: Pixels,
    style: &TextStyle,
    window: &Window,
) -> Vec<Range<usize>> {
    let font_size = style.font_size.to_pixels(window.rem_size());
    let shape = |text: SharedString| {
        let run = style.to_run(text.len());
        window.text_system().shape_line(text, font_size, &[run], None)
    };
    let line = shape(text.clone());
    // Layout rounds to whole pixels of the screen.
    if line.width <= width + px(1.) {
        return Vec::new();
    }
    let mut stops: Vec<(usize, f32)> = Vec::new();
    for (ix, _) in text.char_indices() {
        let x = line.x_for_index(ix).into();
        // Characters that are drawn as one have the same position. Cut only before the first of them.
        stops.pop_if(|(_, last)| *last == x);
        stops.push((ix, x));
    }
    stops.push((text.len(), line.width.into()));
    let ellipsis = shape(ELLIPSIS.into()).width.into();
    cut(&stops, width.into(), ellipsis, matches)
        // The matches alone are too long.
        .or_else(|| cut(&stops, width.into(), ellipsis, &[]))
        .unwrap_or_else(|| iter::once(0..text.len()).collect())
}

/// Chooses what to leave out, so that the rest, with an ellipsis for every part,
/// is at most `width` wide. `None` if there is no room for the matches.
/// `stops` are the places where the text can be cut: byte index and position.
fn cut(stops: &[(usize, f32)], width: f32, ellipsis: f32, matches: &[Range<usize>]) -> Option<Vec<Range<usize>>> {
    let last = stops.len().checked_sub(1)?;
    let total = stops[last].1;
    let position = |ix: usize| stops[stops.partition_point(|(stop, _)| *stop < ix).min(last)].1;
    let length = |part: &Range<usize>| position(part.end) - position(part.start);
    // What is between the first `start` and the last `end` stops, except for the matches.
    let parts = |start: usize, end: usize| -> Vec<Range<usize>> {
        let (mut from, to) = (stops[start].0, stops[last - end].0);
        let mut parts = Vec::new();
        for found in matches {
            if found.end > from && found.start < to {
                parts.push(from..found.start.max(from));
                from = found.end;
            }
        }
        parts.push(from..to.max(from));
        // Shorter ones do not make room for their ellipsis.
        parts.retain(|part| length(part) > ellipsis);
        parts
    };
    let fits = |start: usize, end: usize| {
        let saved = || -> f32 { parts(start, end).iter().map(|part| length(part) - ellipsis).sum() };
        start + end <= last && total - saved() <= width
    };
    if !fits(0, 0) {
        return None;
    }
    let (mut start, mut end) = (0, 0);
    loop {
        // The start says what kind of branch it is, so it gets twice as much room as the end.
        let start_is_next = stops[start].1 <= 2. * (total - stops[last - end].1);
        let longer = [(start + 1, end), (start, end + 1)];
        let [first, second] = if start_is_next { longer } else { [longer[1], longer[0]] };
        (start, end) = if fits(first.0, first.1) {
            first
        } else if fits(second.0, second.1) {
            second
        } else {
            return Some(parts(start, end));
        };
    }
}

/// `name` without `parts`, and where the `matches` are in it.
fn shorten(name: &str, parts: &[Range<usize>], matches: &[Range<usize>]) -> (String, Vec<Range<usize>>) {
    let mut shown = String::new();
    let mut shown_matches = Vec::new();
    let mut from = 0;
    for part in parts.iter().cloned().chain(iter::once(name.len()..name.len())) {
        let offset = shown.len();
        for found in matches {
            let visible = found.start.max(from)..found.end.min(part.start);
            if visible.start < visible.end {
                shown_matches.push(visible.start - from + offset..visible.end - from + offset);
            }
        }
        shown.push_str(&name[from..part.start]);
        if !part.is_empty() {
            shown.push_str(ELLIPSIS);
        }
        from = part.end;
    }
    (shown, shown_matches)
}

impl Element for BranchName {
    type RequestLayoutState = TextStyle;
    type PrepaintState = AnyElement;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, TextStyle) {
        let text_style = self.text_style(window, cx);
        let font_size = text_style.font_size.to_pixels(window.rem_size());
        let run = text_style.to_run(self.name.len());
        let line = window
            .text_system()
            .shape_line(self.name.clone(), font_size, &[run], None);
        let width = line.width.ceil();
        let mut style = Style::default();
        style.size.width = width.into();
        style.size.height = text_style.line_height_in_pixels(window.rem_size()).into();
        style.max_size.width = relative(1.).into();
        // Next to another name, a short one stays whole and the long one gives way.
        style.min_size.width = width.min(rems(10.).to_pixels(window.rem_size())).into();
        (window.request_layout(style, [], cx), text_style)
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        text_style: &mut TextStyle,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let parts = parts_to_leave_out(&self.name, &self.matches, bounds.size.width, text_style, window);
        let (shown, matches) = shorten(&self.name, &parts, &self.matches);
        let highlight = HighlightStyle {
            color: Some(cx.theme().list_highlight_foreground),
            ..HighlightStyle::default()
        };
        let text = StyledText::new(shown).with_highlights(matches.into_iter().map(|range| (range, highlight)));
        let name = self.name.clone();
        let mut line = div()
            .id(self.id)
            .size_full()
            .overflow_hidden()
            .whitespace_nowrap()
            .font_family(text_style.font_family.clone())
            .text_size(text_style.font_size)
            .child(text)
            .when(!parts.is_empty(), |this| {
                this.tooltip(move |window, cx| {
                    let name = name.clone();
                    Tooltip::element(move |_, cx| {
                        ui::mono(name.clone(), cx)
                            .id("branch-tooltip")
                            .test_support()
                            // Fits into the smallest window.
                            .max_w(rems(32.))
                    })
                    .build(window, cx)
                })
            })
            .test_support()
            .into_any_element();
        line.prepaint_as_root(bounds.origin, bounds.size.map(AvailableSpace::Definite), window, cx);
        line
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut TextStyle,
        line: &mut AnyElement,
        window: &mut Window,
        cx: &mut App,
    ) {
        line.paint(window, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `name` in a `width` of that many characters. Matches are in brackets.
    fn shortened(name: &str, search: &str, width: f32) -> Option<String> {
        // Everything outside of ASCII is twice as wide, as Chinese characters are.
        let mut x = 0.;
        let mut stops = vec![(0, x)];
        for (ix, character) in name.char_indices() {
            x += if character.is_ascii() { 1. } else { 2. };
            stops.push((ix + character.len_utf8(), x));
        }
        let mut matches: Vec<_> = search
            .split_whitespace()
            .flat_map(|word| name.match_indices(word))
            .map(|(start, found)| start..start + found.len())
            .collect();
        matches.sort_by_key(|found| found.start);
        let (mut shown, matches) = shorten(name, &cut(&stops, width, 1., &matches)?, &matches);
        for found in matches.iter().rev() {
            shown.insert(found.end, ']');
            shown.insert(found.start, '[');
        }
        Some(shown)
    }

    #[test]
    fn the_middle_is_left_out() {
        assert_eq!(shortened("feature/a-long-name-v2", "", 13.).unwrap(), "feature/…e-v2");
        assert_eq!(shortened("源源源源源源源源", "", 10.).unwrap(), "源源源…源");
        assert_eq!(shortened("feature", "", 7.).unwrap(), "feature");
        assert_eq!(shortened("feature", "", 1.).unwrap(), "…");
        assert_eq!(shortened("feature", "", 0.), None);
    }

    #[test]
    fn matches_stay_visible() {
        let name = "feature/one-two-three-four";
        assert_eq!(shortened(name, "four", 13.).unwrap(), "feature/…[four]");
        assert_eq!(shortened(name, "one", 14.).unwrap(), "featur…[one]…our");
        assert_eq!(shortened(name, "two", 14.).unwrap(), "featur…[two]…our");
        assert_eq!(shortened(name, "one three", 18.).unwrap(), "featu…[one]…[three]…ur");
        assert_eq!(shortened(name, "two", 4.), None);
    }
}
