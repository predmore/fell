//! Where the agent panel sits beside the list and the conversation. No GPUI.
//!
//! The mail panes keep their own layout code. With the panel showing, they
//! are laid out in a region narrower than the window (three panes), or at
//! their usual width and slid left by the list's width so the conversation
//! sits where the list was (the conversation and panel pair). The panel
//! fills what's left on the right.

use crate::present::NARROW_WIDTH;

pub const PANEL_WIDTH_PX: std::ops::RangeInclusive<u16> = 340..=560;
/// The panel is never narrower than this beside another pane.
pub const PANEL_MIN_PX: f32 = *PANEL_WIDTH_PX.start() as f32;
/// Nor wider, when its width is the remembered one.
pub const PANEL_MAX_PX: f32 = *PANEL_WIDTH_PX.end() as f32;
/// Share of the window a panel takes before it has been dragged.
pub const PANEL_DEFAULT_SHARE: f32 = 0.30;
/// The divider between the conversation and the panel.
pub const PANEL_SPLITTER_PX: f32 = 7.0;
/// What the conversation needs around its reading measure: the rule, the
/// conversation's padding and the message card's padding on both sides.
pub const CONVERSATION_CHROME_PX: f32 = 2.0 + 2.0 * (20.0 + 8.0);

/// Which part of the window has the keyboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Focus {
    List,
    Conversation,
    Agent,
}

/// One pane full width, from `z` in the panel. (`z` in the mail panes is
/// the session's own `full_width`.)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Full {
    Agent,
}

/// The two panes a window between [`NARROW_WIDTH`] and the three-pane
/// width shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Pair {
    #[default]
    ListConversation,
    ConversationAgent,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Input {
    pub width: f32,
    /// The list's width beside the conversation in a window this wide.
    pub list_width: f32,
    /// The narrowest list beside the conversation and the panel: a saved
    /// split keeps its width, while the automatic list can give way down
    /// to its minimum.
    pub list_floor: f32,
    /// The list divider.
    pub list_splitter: f32,
    /// The reader's width the three panes keep, in pixels: its frame with
    /// the automatic split, its reading measure with a saved one.
    pub measure: f32,
    /// The panel's remembered width, if it has been dragged.
    pub panel_width: Option<f32>,
    pub open: bool,
    pub focus: Focus,
    /// The pair on screen before this layout, for a focused conversation.
    pub pair: Pair,
    pub full: Option<Full>,
}

/// What the window shows.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Arrangement {
    /// No panel: the mail panes have the whole window, as before.
    Mail,
    /// List, conversation and panel side by side. The mail panes are laid
    /// out `mail_width` wide.
    Three { mail_width: f32, panel_width: f32 },
    /// Two panes: list and conversation, with the panel open but off screen.
    ListConversation,
    /// Two panes: the mail region is laid out `mail_width` wide and drawn
    /// `shift` to the left, so the list is off screen and the conversation
    /// starts at the left edge. The panel fills the right.
    ConversationAgent {
        mail_width: f32,
        shift: f32,
        panel_width: f32,
    },
    /// The panel alone: narrow windows, or `z` in the panel.
    AgentOnly,
}

impl Arrangement {
    pub fn panel_visible(self) -> bool {
        matches!(
            self,
            Self::Three { .. } | Self::ConversationAgent { .. } | Self::AgentOnly
        )
    }

    /// The pair this arrangement shows, if it is one.
    pub fn pair(self) -> Option<Pair> {
        match self {
            Self::ListConversation => Some(Pair::ListConversation),
            Self::ConversationAgent { .. } => Some(Pair::ConversationAgent),
            _ => None,
        }
    }

    /// Width of the panel on screen, 0 when hidden.
    pub fn panel_width(self, window: f32) -> f32 {
        match self {
            Self::Three { panel_width, .. } | Self::ConversationAgent { panel_width, .. } => {
                panel_width
            }
            Self::AgentOnly => window,
            Self::Mail | Self::ListConversation => 0.0,
        }
    }
}

/// The panel's width before anything is taken from it.
pub fn preferred_panel_width(width: f32, remembered: Option<f32>) -> f32 {
    remembered
        .unwrap_or(width * PANEL_DEFAULT_SHARE)
        .round()
        .clamp(PANEL_MIN_PX, PANEL_MAX_PX)
}

/// The conversation's narrowest width that keeps its reading measure.
pub fn conversation_min(measure: f32) -> f32 {
    measure + CONVERSATION_CHROME_PX
}

/// The narrowest window that shows all three panes.
pub fn three_pane_min(input: &Input) -> f32 {
    input.list_floor
        + input.list_splitter
        + conversation_min(input.measure)
        + PANEL_SPLITTER_PX
        + PANEL_MIN_PX
}

pub fn arrange(input: &Input) -> Arrangement {
    let width = input.width;
    if !input.open {
        return Arrangement::Mail;
    }
    if input.full == Some(Full::Agent) {
        return Arrangement::AgentOnly;
    }
    if width < NARROW_WIDTH {
        return if input.focus == Focus::Agent {
            Arrangement::AgentOnly
        } else {
            Arrangement::ListConversation
        };
    }
    if width >= three_pane_min(input) {
        // The panel gives up width, down to its floor, before the window
        // drops to two panes, so the conversation keeps its measure.
        let room = width
            - input.list_floor
            - input.list_splitter
            - conversation_min(input.measure)
            - PANEL_SPLITTER_PX;
        let panel_width = preferred_panel_width(width, input.panel_width).min(room);
        return Arrangement::Three {
            mail_width: width - panel_width - PANEL_SPLITTER_PX,
            panel_width,
        };
    }
    let pair = match input.focus {
        Focus::List => Pair::ListConversation,
        Focus::Agent => Pair::ConversationAgent,
        Focus::Conversation => input.pair,
    };
    match pair {
        Pair::ListConversation => Arrangement::ListConversation,
        Pair::ConversationAgent => {
            // The panel takes the list's place and width, so the
            // conversation keeps its width, unless the list is narrower
            // than the panel's floor. Then the conversation gives way.
            let shift = input.list_width + input.list_splitter;
            let panel_width = input.list_width.max(PANEL_MIN_PX);
            let mail_width = width - (panel_width - input.list_width);
            Arrangement::ConversationAgent {
                mail_width,
                shift,
                panel_width,
            }
        }
    }
}

/// A drag can change the panel's width only when all three panes show.
pub fn panel_drag_max(input: &Input) -> Option<f32> {
    matches!(arrange(input), Arrangement::Three { .. }).then(|| {
        (input.width
            - input.list_floor
            - input.list_splitter
            - conversation_min(input.measure)
            - PANEL_SPLITTER_PX)
            .clamp(PANEL_MIN_PX, PANEL_MAX_PX)
    })
}

/// Where focus goes for a pane key, given which panes are open. `None`
/// leaves it where it is.
pub fn pane_move(
    from: Focus,
    right: bool,
    panel_open: bool,
    can_open_thread: bool,
) -> Option<Focus> {
    match (from, right) {
        (Focus::List, true) if can_open_thread => Some(Focus::Conversation),
        (Focus::Conversation, true) if panel_open => Some(Focus::Agent),
        (Focus::Conversation, false) => Some(Focus::List),
        // From the panel the conversation is to the left, even when no
        // thread is open: it shows its empty state.
        (Focus::Agent, false) => Some(Focus::Conversation),
        _ => None,
    }
}

/// `Ctrl-w w`: the next pane, wrapping.
pub fn pane_cycle(from: Focus, panel_open: bool, can_open_thread: bool) -> Option<Focus> {
    let next = match from {
        Focus::List if can_open_thread => Focus::Conversation,
        Focus::List if panel_open => Focus::Agent,
        Focus::List => return None,
        Focus::Conversation if panel_open => Focus::Agent,
        Focus::Conversation => Focus::List,
        Focus::Agent => Focus::List,
    };
    Some(next)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(width: f32) -> Input {
        Input {
            width,
            list_width: 380.0,
            list_floor: 380.0,
            list_splitter: 7.0,
            measure: 587.0,
            panel_width: None,
            open: true,
            focus: Focus::Agent,
            pair: Pair::ListConversation,
            full: None,
        }
    }

    #[test]
    fn closed_panel_leaves_the_mail_layout_alone() {
        let mut closed = input(1600.0);
        closed.open = false;
        assert_eq!(arrange(&closed), Arrangement::Mail);
    }

    #[test]
    fn three_panes_keep_the_reading_measure() {
        let wide = input(1600.0);
        let Arrangement::Three {
            mail_width,
            panel_width,
        } = arrange(&wide)
        else {
            panic!("three panes at 1600 px");
        };
        assert_eq!(panel_width, 480.0);
        let conversation = mail_width - wide.list_width - wide.list_splitter;
        assert!(conversation >= conversation_min(wide.measure));
    }

    #[test]
    fn an_automatic_list_gives_way_before_two_panes() {
        // The automatic list would take 1075 px of a 1920 px window
        // without the panel; beside it, the list can narrow to 340 px.
        let mut wide = input(1920.0);
        wide.list_width = 1075.0;
        wide.list_floor = 340.0;
        wide.measure = 780.0;
        let Arrangement::Three { panel_width, .. } = arrange(&wide) else {
            panic!("three panes at 1920 px");
        };
        assert_eq!(panel_width, PANEL_MAX_PX);
        let mut tile = wide;
        tile.width = three_pane_min(&wide) - 1.0;
        assert!(matches!(
            arrange(&tile),
            Arrangement::ConversationAgent { .. }
        ));
    }

    #[test]
    fn the_panel_gives_way_to_its_floor_before_two_panes() {
        let min = three_pane_min(&input(0.0));
        let at = input(min);
        let Arrangement::Three { panel_width, .. } = arrange(&at) else {
            panic!("three panes at the minimum");
        };
        assert_eq!(panel_width, PANEL_MIN_PX);
        assert!(matches!(
            arrange(&input(min - 1.0)),
            Arrangement::ConversationAgent { .. }
        ));
    }

    #[test]
    fn half_screen_tiles_pair_panes_by_focus() {
        let mut tile = input(960.0);
        tile.focus = Focus::List;
        assert_eq!(arrange(&tile), Arrangement::ListConversation);
        tile.focus = Focus::Agent;
        let Arrangement::ConversationAgent {
            mail_width,
            shift,
            panel_width,
        } = arrange(&tile)
        else {
            panic!("conversation and panel");
        };
        // The conversation keeps the width it had beside the list.
        assert_eq!(mail_width, 960.0);
        assert_eq!(shift, 387.0);
        assert_eq!(panel_width, 380.0);
        tile.focus = Focus::Conversation;
        tile.pair = Pair::ConversationAgent;
        assert!(matches!(
            arrange(&tile),
            Arrangement::ConversationAgent { .. }
        ));
        tile.pair = Pair::ListConversation;
        assert_eq!(arrange(&tile), Arrangement::ListConversation);
    }

    #[test]
    fn a_narrow_list_lets_the_conversation_give_way_to_the_panel_floor() {
        let mut tile = input(950.0);
        tile.list_width = 300.0;
        let Arrangement::ConversationAgent {
            mail_width,
            panel_width,
            shift,
        } = arrange(&tile)
        else {
            panic!("conversation and panel");
        };
        assert_eq!(panel_width, PANEL_MIN_PX);
        assert_eq!(mail_width, 910.0);
        // The conversation runs from the left edge to the panel's divider.
        assert_eq!(mail_width - shift + PANEL_SPLITTER_PX + panel_width, 950.0);
    }

    #[test]
    fn narrow_windows_show_one_pane() {
        let mut narrow = input(700.0);
        assert_eq!(arrange(&narrow), Arrangement::AgentOnly);
        narrow.focus = Focus::Conversation;
        assert_eq!(arrange(&narrow), Arrangement::ListConversation);
    }

    #[test]
    fn full_width_shows_one_pane() {
        let mut full = input(1600.0);
        full.full = Some(Full::Agent);
        assert_eq!(arrange(&full), Arrangement::AgentOnly);
    }

    #[test]
    fn dragging_the_panel_never_drops_a_pane() {
        let wide = input(1400.0);
        let mut dragged = wide;
        dragged.panel_width = panel_drag_max(&wide);
        assert!(dragged.panel_width.is_some());
        assert!(matches!(arrange(&dragged), Arrangement::Three { .. }));
    }

    #[test]
    fn the_agent_divider_cannot_resize_a_fixed_layout() {
        assert_eq!(panel_drag_max(&input(960.0)), None);
        let mut full = input(1600.0);
        full.full = Some(Full::Agent);
        assert_eq!(panel_drag_max(&full), None);
    }

    #[test]
    fn pane_keys_move_along_list_conversation_panel() {
        assert_eq!(
            pane_move(Focus::Conversation, true, true, true),
            Some(Focus::Agent)
        );
        assert_eq!(pane_move(Focus::Conversation, true, false, true), None);
        assert_eq!(
            pane_move(Focus::Agent, false, true, true),
            Some(Focus::Conversation)
        );
        assert_eq!(pane_move(Focus::Agent, true, true, true), None);
        assert_eq!(pane_move(Focus::List, true, true, false), None);
        assert_eq!(pane_cycle(Focus::Agent, true, true), Some(Focus::List));
        assert_eq!(pane_cycle(Focus::List, true, false), Some(Focus::Agent));
    }
}
