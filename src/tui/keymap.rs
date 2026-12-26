/// Keybinding reference displayed in the help modal and status bar.
pub const STATUS_HINTS: &str = "[Ctrl+W] WS  [Ctrl+F] Files  [Ctrl+R] Retry  [?] Help";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HelpAccent {
    Cyan,
    Magenta,
    Blue,
    Green,
    Yellow,
    Red,
}

pub struct HelpSection {
    pub title: &'static str,
    pub accent: HelpAccent,
    pub key_is_command: bool,
    pub items: &'static [(&'static str, &'static str)],
}

pub const HELP_SECTIONS: &[HelpSection] = &[
    HelpSection {
        title: "Navigation & Chat",
        accent: HelpAccent::Cyan,
        key_is_command: false,
        items: &[
            ("Enter", "Send message (or accept autocomplete)"),
            ("Alt+Enter", "Insert newline in input"),
            ("Up / Down", "Input history (or move in autocomplete)"),
            ("PgUp / PgDn", "Scroll conversation history"),
            ("Home / End", "Chat top/bottom (empty), else line edge"),
            ("Ctrl+A / Ctrl+E", "Move cursor to start / end of input"),
            ("Ctrl+B / H / D", "Move left / backspace / delete char"),
            ("Ctrl+U / K / Y", "Kill to start / kill to end / yank"),
            ("Alt+B / Alt+F", "Move by word (also Ctrl+Left/Right)"),
            ("Alt+Bksp / Alt+D", "Kill previous / next word"),
            ("Tab", "Accept highlighted autocomplete item"),
            ("Ctrl+C", "Cancel turn (press twice to quit)"),
            ("?", "Open this help modal (when empty)"),
        ],
    },
    HelpSection {
        title: "Input Triggers",
        accent: HelpAccent::Magenta,
        key_is_command: true,
        items: &[
            ("/", "Slash commands autocomplete"),
            ("!", "Run local shell (! cmd = no history, Del in menu)"),
            ("+", "Insert skill reference (+skill)"),
            ("@", "Attach file or note (@file / @note:name)"),
        ],
    },
    HelpSection {
        title: "Workspace & Rune Notes",
        accent: HelpAccent::Blue,
        key_is_command: false,
        items: &[
            ("Ctrl+W / /ws", "Workspace Manager (n/e/d/Enter)"),
            ("Ctrl+F", "Browse markdown files (@note / $EDITOR)"),
            ("Ctrl+R", "Reconnect / re-check rune notes server"),
            (
                "Ctrl+Q / /queue",
                "Remote worker prompt queue (Delete cancels)",
            ),
        ],
    },
    HelpSection {
        title: "Slash Commands",
        accent: HelpAccent::Green,
        key_is_command: true,
        items: &[
            ("/ws", "Open Workspace Manager"),
            ("/files", "Browse workspace markdown files"),
            ("/reconnect", "Retry connecting to rune notes server"),
            ("/login", "Authenticate with rune notes (PKCE/Local)"),
            ("/model [name]", "Switch LLM model (omit name for picker)"),
            ("/thinking [lv]", "Switch thinking level (omit for picker)"),
            ("/policy", "Show policy mode and allowlist counts"),
            ("/clear", "Clear current chat view"),
            ("/help", "Show this help modal"),
            ("/quit", "Exit Rune TUI"),
        ],
    },
    HelpSection {
        title: "Approval Modal",
        accent: HelpAccent::Yellow,
        key_is_command: false,
        items: &[
            ("y", "Allow once"),
            ("a", "Allow always (add to runtime allowlist)"),
            ("n / Esc", "Deny tool execution"),
        ],
    },
    HelpSection {
        title: "Reconnect Modal",
        accent: HelpAccent::Red,
        key_is_command: false,
        items: &[
            ("r", "Retry connection"),
            ("l", "Re-login to rune notes"),
            ("w", "Switch / manage workspace"),
            ("q", "Quit Rune TUI"),
        ],
    },
];

pub const SLASH_COMMANDS: &[(&str, &str)] = &[
    ("/ws", "Open Workspace Manager"),
    ("/files", "Browse workspace markdown files"),
    ("/reconnect", "Retry rune notes connection"),
    ("/login", "Re-authenticate with rune notes"),
    ("/model", "Switch LLM model (or open picker)"),
    ("/thinking", "Switch thinking level (or open picker)"),
    ("/policy", "Show sandbox policy summary"),
    ("/queue", "View/cancel remote worker prompt queue"),
    ("/clear", "Clear chat transcript"),
    ("/help", "Show keybindings help"),
    ("/quit", "Exit Rune TUI"),
];
