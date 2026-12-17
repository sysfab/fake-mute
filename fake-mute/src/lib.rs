use std::cell::{Cell, RefCell};

use exports::sunbird::plugin::{gateway_send_handler, ui_handler};
use sunbird::plugin::{
    discord_write::{VoiceAction, voice},
    gateway::{Filter, Payload, Subscription, subscribe},
    gateway_send::{self, SendHook},
    host::{current_user, sleep},
    types::{Icon, Place},
    ui::{Button, ButtonStyle, Component, Mounted, Node, mount},
};
use sunbird_sdk::{Event, Slot};

// Discord Gateway opcode for VOICE_STATE_UPDATE.
const OP_VOICE_STATE_UPDATE: u32 = 4;

// 24x24 icons and diagonal slash.
const MIC: &str = "M12 2a4 4 0 0 0-4 4v5a4 4 0 0 0 8 0V6a4 4 0 0 0-4-4Zm-6 9a1 1 0 1 0-2 0 8 8 0 0 0 7 7.93V21H8a1 1 0 1 0 0 2h8a1 1 0 1 0 0-2h-3v-2.07A8 8 0 0 0 20 11a1 1 0 1 0-2 0 6 6 0 0 1-12 0Z";
const HEADPHONES: &str = "M12 3a9 9 0 0 0-9 9v7a2 2 0 0 0 2 2h2a2 2 0 0 0 2-2v-4a2 2 0 0 0-2-2H5v-1a7 7 0 0 1 14 0v1h-2a2 2 0 0 0-2 2v4a2 2 0 0 0 2 2h2a2 2 0 0 0 2-2v-7a9 9 0 0 0-9-9Z";
const SLASH: &str = r##"<mask id="gap"><rect fill="white" width="24" height="24"/><path d="M23.27 4.73 19.27 .73 -.27 20.27 3.73 24.27Z"/></mask><path fill="#f23f42" d="M22.7 2.7a1 1 0 0 0-1.4-1.4l-20 20a1 1 0 1 0 1.4 1.4Z"/>"##;

#[derive(Clone, Copy, PartialEq, Eq, sunbird_sdk::Tag)]
enum Hook {
    FakeMute,
    FakeDeafen,
    Voice,
    SendVoice,
}

#[derive(Clone, Copy)]
enum Toggle {
    Mute,
    Deafen,
}

impl Toggle {
    const ALL: [Self; 2] = [Self::Mute, Self::Deafen];

    fn from_hook(hook: Hook) -> Option<Self> {
        match hook {
            Hook::FakeMute => Some(Self::Mute),
            Hook::FakeDeafen => Some(Self::Deafen),
            _ => None,
        }
    }

    fn hook(self) -> Hook {
        match self {
            Self::Mute => Hook::FakeMute,
            Self::Deafen => Hook::FakeDeafen,
        }
    }

    fn json_key(self) -> &'static str {
        match self {
            Self::Mute => "self_mute",
            Self::Deafen => "self_deaf",
        }
    }

    fn is_active(self) -> bool {
        ACTIVE.with(|flags| flags[self as usize].get())
    }

    fn set_active(self, active: bool) {
        ACTIVE.with(|flags| flags[self as usize].set(active));
    }

    fn button(self, active: bool) -> Component {
        let (path, label) = match (self, active) {
            (Self::Mute, false) => (MIC, "Fake Mute"),
            (Self::Mute, true) => (MIC, "Unmute (Fake)"),
            (Self::Deafen, false) => (HEADPHONES, "Fake Deafen"),
            (Self::Deafen, true) => (HEADPHONES, "Undeafen (Fake)"),
        };
        action_button(path, label, active)
    }

    fn create_node(self) -> Result<Node, String> {
        Ok(Node::create(self.hook().into(), &self.button(false))?)
    }
}

#[derive(Default)]
struct State {
    nodes: [Option<Node>; 2],
    mounted: Vec<Mounted>,
    hooks: Vec<Subscription>,
    send_hook: Option<SendHook>,
    me: Option<u64>,
    session: Option<String>,
    channel: Option<u64>,
}

impl State {
    fn set_in_call(&mut self, in_call: bool) {
        if in_call {
            if self.mounted.is_empty() {
                self.mounted.extend(
                    self.nodes
                        .iter()
                        .flatten()
                        .filter_map(|node| mount(Slot::AccountActions.name(), node).ok()),
                );
            }
            return;
        }

        self.mounted.clear();
        for toggle in Toggle::ALL {
            toggle.set_active(false);
        }
        for toggle in Toggle::ALL {
            self.update_button(toggle, false);
        }
    }

    fn update_button(&self, toggle: Toggle, active: bool) {
        if let Some(node) = &self.nodes[toggle as usize] {
            let _ = node.update(&toggle.button(active));
        }
    }
}

thread_local! {
    static ACTIVE: [Cell<bool>; 2] = const { [Cell::new(false), Cell::new(false)] };
    static IN_FLIGHT: Cell<bool> = const { Cell::new(false) };
    static STATE: RefCell<State> = RefCell::default();
}

fn action_button(path: &str, label: &str, toggled: bool) -> Component {
    let (style, slash, attrs) = if toggled {
        (
            ButtonStyle::Danger,
            SLASH,
            r##" fill="#f23f42" mask="url(#gap)""##,
        )
    } else {
        (ButtonStyle::Icon, "", "")
    };

    Component::Button(Button {
        label: label.to_owned(),
        icon: Some(Icon::Svg(format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24">{slash}<path{attrs} d="{path}"/></svg>"#
        ))),
        style,
        active: false,
        disabled: false,
    })
}

fn force_flag(payload: &str, key: &str) -> Option<String> {
    for sep in [":", ": "] {
        let target = format!(r#""{key}"{sep}false"#);
        if payload.contains(&target) {
            return Some(payload.replace(&target, &format!(r#""{key}"{sep}true"#)));
        }
    }
    None
}

/// Flips mute twice so Discord sends a fresh VOICE_STATE_UPDATE frame
/// while keeping your local mic state unchanged.
async fn flush_voice_state() {
    if IN_FLIGHT.replace(true) {
        return;
    }
    let _ = voice(VoiceAction::ToggleMute).await;
    sleep(50).await;
    let _ = voice(VoiceAction::ToggleMute).await;
    IN_FLIGHT.set(false);
}

struct VoiceManipulator;

#[sunbird_sdk::plugin(
    grants: [discord_write, gateway, gateway_send],
    description: "Fake mute and fake deafen buttons in the account bar while in a call (Desktop)",
    version: "1.0.0",
    author: "sysfab",
    platform: "desktop",
    tags: Hook,
)]
impl Plugin for VoiceManipulator {
    async fn init() -> Result<(), String> {
        let mute_node = Toggle::Mute.create_node()?;
        let deafen_node = Toggle::Deafen.create_node()?;

        let all = Filter {
            channel: None,
            guild: None,
            author: None,
        };
        let hooks = vec![
            subscribe(Hook::Voice.into(), Event::Ready.name(), all)?,
            subscribe(Hook::Voice.into(), Event::VoiceStateUpdate.name(), all)?,
        ];
        let send_hook = gateway_send::intercept(Hook::SendVoice.into(), OP_VOICE_STATE_UPDATE)
            .map_err(|err| format!("failed to hook gateway send: {err:?}"))?;

        STATE.with_borrow_mut(|state| {
            state.nodes = [Some(mute_node), Some(deafen_node)];
            state.hooks = hooks;
            state.send_hook = Some(send_hook);
            state.me = current_user();
        });
        Ok(())
    }

    async fn gateway_event(_tag: Hook, payload: &Payload) {
        let json = payload.json();
        if payload.event() == Event::Ready.name() {
            let me = json
                .get("user")
                .and_then(|user| user.get("id"))
                .and_then(|id| id.unsigned());
            let session = json.get("session_id").and_then(|id| id.text());

            STATE.with_borrow_mut(|state| {
                state.me = me.or(state.me);
                state.session = session;
            });
            return;
        }

        let Some(user) = json.get("user_id").and_then(|id| id.unsigned()) else {
            return;
        };
        let channel = json.get("channel_id").and_then(|id| id.unsigned());
        let session = json.get("session_id").and_then(|id| id.text());

        STATE.with_borrow_mut(|state| {
            if Some(user) != state.me {
                return;
            }
            let same_session = state.session.is_none() || session == state.session;
            let active_channel = if same_session { channel } else { None };
            if active_channel == state.channel {
                return;
            }
            state.channel = active_channel;
            state.set_in_call(active_channel.is_some());
        });
    }

    fn gateway_send(_tag: Hook, op: u32, d: String) -> gateway_send_handler::Verdict {
        if op != OP_VOICE_STATE_UPDATE {
            return gateway_send_handler::Verdict::Keep;
        }

        let mut patched = d;
        let mut changed = false;

        for toggle in Toggle::ALL {
            if toggle.is_active()
                && let Some(next) = force_flag(&patched, toggle.json_key())
            {
                patched = next;
                changed = true;
            }
        }

        if changed {
            gateway_send_handler::Verdict::Replace(patched)
        } else {
            gateway_send_handler::Verdict::Keep
        }
    }

    async fn ui_event(tag: Hook, event: ui_handler::Event, _place: Place) {
        if !matches!(event, ui_handler::Event::Press) {
            return;
        }
        let Some(toggle) = Toggle::from_hook(tag) else {
            return;
        };

        let active = !toggle.is_active();
        toggle.set_active(active);
        STATE.with_borrow(|state| state.update_button(toggle, active));

        flush_voice_state().await;
    }
}
