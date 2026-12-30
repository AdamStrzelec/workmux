//! What the sidebar shows about memory and dev servers.
//!
//! The daemon measures it once for every sidebar (`daemon::usage`), the
//! snapshot carries it, `usage_ui` draws it and `usage_menu` chooses what to
//! show.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::usage::ScopedWindow;

/// One piece of information that can be switched on and off.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InfoItem {
    /// Memory of the agent's window.
    Memory,
    /// Colour and the limit itself next to a window that gets close to it.
    LimitColors,
    /// Arrow next to a window whose memory keeps growing.
    Trend,
    /// Dev servers running in the agent's window.
    DevServer,
    /// Memory of the whole account.
    AccountMemory,
    /// Number of dev servers on the account.
    DevServers,
    /// The memory limit per window and what happens above it.
    Limit,
    /// When a window was last over the limit.
    LastOver,
    /// Processes that `workmux cleanup` would close.
    Leftovers,
    /// Used part of the Claude plan limits and the time until they reset.
    ClaudeUsage,
}

impl InfoItem {
    /// Every item in the order of the menu: agents first, then the footer.
    pub const ALL: [Self; 10] = [
        Self::Memory,
        Self::LimitColors,
        Self::Trend,
        Self::DevServer,
        Self::AccountMemory,
        Self::DevServers,
        Self::Limit,
        Self::LastOver,
        Self::Leftovers,
        Self::ClaudeUsage,
    ];

    /// The name used in the config and in settings.json.
    pub fn key(self) -> &'static str {
        match self {
            Self::Memory => "memory",
            Self::LimitColors => "limit_colors",
            Self::Trend => "trend",
            Self::DevServer => "dev_server",
            Self::AccountMemory => "account_memory",
            Self::DevServers => "dev_servers",
            Self::Limit => "limit",
            Self::LastOver => "last_over",
            Self::Leftovers => "leftovers",
            Self::ClaudeUsage => "claude_usage",
        }
    }

    /// Unknown names give `None`, so that settings written by a newer version
    /// still load.
    pub fn parse(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|item| item.key() == key)
    }

    /// Whether the item is shown with each agent rather than in the footer.
    pub fn per_agent(self) -> bool {
        matches!(
            self,
            Self::Memory | Self::LimitColors | Self::Trend | Self::DevServer
        )
    }
}

/// The items to show: the choice made in the menu, else the config, else all.
pub(super) fn selected_items(configured: Option<&[InfoItem]>) -> Vec<InfoItem> {
    resolve(saved_items(), configured)
}

/// For a snapshot of a daemon that is too old to measure. The menu then still
/// shows what is switched on.
pub(super) fn from_older_daemon() -> UsageSnapshot {
    UsageSnapshot {
        items: selected_items(None),
        ..Default::default()
    }
}

fn saved_items() -> Option<Vec<String>> {
    crate::state::StateStore::new()
        .ok()?
        .load_settings()
        .ok()?
        .sidebar_info
}

fn resolve(saved: Option<Vec<String>>, configured: Option<&[InfoItem]>) -> Vec<InfoItem> {
    let chosen: Vec<InfoItem> = match (saved, configured) {
        (Some(saved), _) => saved
            .iter()
            .filter_map(|key| InfoItem::parse(key))
            .collect(),
        (None, Some(configured)) => configured.to_vec(),
        (None, None) => InfoItem::ALL.to_vec(),
    };
    // One order whatever the source, so that equal choices compare equal.
    InfoItem::ALL
        .into_iter()
        .filter(|item| chosen.contains(item))
        .collect()
}

/// What the daemon publishes. Values of items that are switched off are left
/// out. A value that is missing although its item is on could not be measured,
/// and nothing is shown for it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UsageSnapshot {
    /// The items that are switched on.
    pub items: Vec<InfoItem>,
    /// By window ID of the multiplexer.
    pub windows: BTreeMap<String, WindowUsage>,
    pub account: Option<AccountMemory>,
    pub dev_servers: Option<usize>,
    /// `cleanup.max_dev_servers`, set only together with `dev_servers`.
    pub max_dev_servers: Option<u32>,
    pub leftovers: Option<usize>,
    /// Unix time of the last entry about the limit in the cleanup log.
    pub last_over: Option<u64>,
    pub limit: Option<WindowLimit>,
    /// One entry for each limit the plan has, with the label to show.
    pub claude: Vec<ScopedWindow>,
}

impl UsageSnapshot {
    pub fn shows(&self, item: InfoItem) -> bool {
        self.items.contains(&item)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowUsage {
    /// Rounded to a tenth of a GB, so that small changes redraw nothing.
    pub memory_bytes: u64,
    /// Memory has been growing for a while.
    pub rising: bool,
    pub servers: Vec<DevServer>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DevServer {
    /// Short name of the tool, such as `next` or `vite`.
    pub name: String,
    pub port: Option<u16>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountMemory {
    /// Rounded like the memory of a window.
    pub used_bytes: u64,
    pub total_bytes: Option<u64>,
}

/// The limit of one window. Also sent for `limit_colors` alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowLimit {
    pub bytes: u64,
    /// The largest command of a window over the limit is closed rather than
    /// only written to the log.
    pub closes: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_match_the_config_form() {
        for item in InfoItem::ALL {
            assert_eq!(
                serde_json::to_value(item).unwrap(),
                serde_json::json!(item.key())
            );
            assert_eq!(InfoItem::parse(item.key()), Some(item));
        }
    }

    #[test]
    fn the_menu_wins_over_the_config_and_everything_is_on_by_default() {
        use InfoItem::{AccountMemory, Memory};
        assert_eq!(resolve(None, None), InfoItem::ALL);
        assert_eq!(
            resolve(None, Some(&[AccountMemory, Memory])),
            [Memory, AccountMemory]
        );
        assert_eq!(resolve(None, Some(&[])), []);
        let saved = vec!["memory".to_string(), "from_the_future".to_string()];
        assert_eq!(resolve(Some(saved), Some(&[AccountMemory])), [Memory]);
        assert_eq!(resolve(Some(Vec::new()), None), []);
    }
}
