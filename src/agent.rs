#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Agent {
    Claude,
    Codex,
    Antigravity,
}

/// `Down` covers a process that died, keeps restarting or lost its login.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Remote {
    Off,
    Up,
    Down,
}

impl Agent {
    pub const ALL: [Self; 3] = [Self::Claude, Self::Codex, Self::Antigravity];

    pub fn title(self) -> &'static str {
        match self {
            Self::Claude => "Claude Code",
            Self::Codex => "Codex",
            Self::Antigravity => "Antigravity",
        }
    }

    /// The instance of `agentbako-remote@.service` in a box.
    pub fn id(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Antigravity => "antigravity",
        }
    }

    /// The folders in the home of a box that hold its conversations.
    pub fn conversations(self) -> &'static [&'static str] {
        match self {
            Self::Claude => &[".claude/projects"],
            Self::Codex => &[".codex/sessions", ".codex/archived_sessions"],
            Self::Antigravity => &[".gemini/antigravity-cli/brain"],
        }
    }

    /// Succeeds only while logged in.
    pub fn login_check(self) -> &'static [&'static str] {
        match self {
            Self::Claude => &["claude", "auth", "status"],
            Self::Codex => &["codex", "login", "status"],
            Self::Antigravity => &["agy", "login", "--status"],
        }
    }

    pub fn login_command(self) -> &'static [&'static str] {
        match self {
            Self::Claude => &["claude", "auth", "login"],
            Self::Codex => &["codex", "login", "--device-auth"],
            Self::Antigravity => &["agy", "login"],
        }
    }
}
