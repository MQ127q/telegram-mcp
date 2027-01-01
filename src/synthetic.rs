use std::{collections::BTreeSet, ffi::OsString};

use serde::Serialize;

#[derive(Clone, Copy, Serialize)]
pub struct Chat {
    pub id: &'static str,
    pub title: &'static str,
}

#[derive(Clone, Copy, Serialize)]
pub struct Message {
    pub id: i32,
    text: &'static str,
}

struct Fixture {
    chat: Chat,
    // Newest message first, with IDs local to the fixture chat.
    messages: &'static [Message],
}

const FIXTURES: &[Fixture] = &[
    Fixture {
        chat: Chat {
            id: "fixture-project",
            title: "Synthetic project chat",
        },
        messages: &[
            Message {
                id: 104,
                text: "The sample handoff is ready for review.",
            },
            Message {
                id: 103,
                text: "The mock launch date is Friday.",
            },
            Message {
                id: 102,
                text: "The demo uses generated data.",
            },
            Message {
                id: 101,
                text: "Welcome to the sample project.",
            },
        ],
    },
    Fixture {
        chat: Chat {
            id: "fixture-notes",
            title: "Synthetic notes chat",
        },
        messages: &[Message {
            id: 101,
            text: "Bring the imaginary notebook to the demo.",
        }],
    },
];

pub fn fixture_chats() -> impl Iterator<Item = Chat> {
    FIXTURES.iter().map(|fixture| fixture.chat)
}

pub fn fixture_chat(id: &str) -> Option<(Chat, &'static [Message])> {
    FIXTURES
        .iter()
        .find(|fixture| fixture.chat.id == id)
        .map(|fixture| (fixture.chat, fixture.messages))
}

#[derive(Clone)]
pub struct Synthetic {
    allowed: BTreeSet<&'static str>,
}

impl Synthetic {
    pub fn from_args(args: &[OsString]) -> Result<Self, &'static str> {
        let mut allowed = BTreeSet::new();
        for pair in args.chunks(2) {
            let [flag, id] = pair else {
                return Err("Expected an --allow-chat option followed by a fixture ID.");
            };
            if flag != "--allow-chat" {
                return Err("Unsupported command-line option.");
            }
            let fixture = FIXTURES
                .iter()
                .find(|fixture| id == fixture.chat.id)
                .ok_or("Unknown fixture ID.")?;
            allowed.insert(fixture.chat.id);
        }
        Ok(Self { allowed })
    }

    pub fn allowed_chat_ids(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.allowed.iter().copied()
    }

    pub fn chat(&self, id: &str) -> Option<(Chat, &'static [Message])> {
        if !self.allowed.contains(id) {
            return None;
        }
        fixture_chat(id)
    }
}
