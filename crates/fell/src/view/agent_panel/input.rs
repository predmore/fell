use std::ops::Range;

use gpui::{
    Bounds, Context, ElementInputHandler, Entity, EntityInputHandler, FocusHandle, IntoElement,
    Pixels, Point, Styled, UTF16Selection, Window, canvas,
};

use crate::agent_panel::{Cursor, Mode, Prompt};
use crate::model::Overlay;
use crate::text_field::{from_utf16, to_utf16};

use super::Inbox;

/// Register the caret's rectangle so the input method can place its popup
/// beside the text being composed.
pub(super) fn caret_input(focus: FocusHandle, entity: Entity<Inbox>) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, (), window, cx| {
            window.handle_input(&focus, ElementInputHandler::new(bounds, entity), cx);
        },
    )
    .size_full()
}

impl Inbox {
    fn editing_agent_prompt(&mut self) -> Option<&mut Prompt> {
        let panel = &mut self.session.agent_panel;
        (self.session.agent_focused
            && self.session.overlay == Overlay::None
            && panel.open
            && panel.cursor == Some(Cursor::Prompt)
            && panel.prompt.mode == Mode::Insert)
            .then_some(&mut panel.prompt)
    }
}

impl EntityInputHandler for Inbox {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let text = self.editing_agent_prompt()?.text();
        let range = from_utf16(text, range);
        *adjusted = Some(to_utf16(text, range.clone()));
        Some(text[range].to_owned())
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let prompt = self.editing_agent_prompt()?;
        let caret = prompt.caret();
        Some(UTF16Selection {
            range: to_utf16(prompt.text(), caret..caret),
            reversed: false,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        let prompt = &self.session.agent_panel.prompt;
        Some(to_utf16(prompt.text(), prompt.marked()?))
    }

    fn unmark_text(&mut self, _: &mut Window, _: &mut Context<Self>) {
        self.session.agent_panel.prompt.unmark();
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(prompt) = self.editing_agent_prompt() {
            prompt.replace_input(range, text);
            cx.notify();
        }
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selection: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(prompt) = self.editing_agent_prompt() {
            prompt.mark_input(range, text, selection);
            cx.notify();
        }
    }

    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        bounds: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        self.editing_agent_prompt().map(|_| bounds)
    }

    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}
