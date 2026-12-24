// Nomo: serialize XIM context creation across the asynchronous window and IM handshakes.

use x11rb::protocol::{Event, xproto};
use xim::{AHashMap, AttributeName, Client, ClientError, ClientHandler, InputStyle};

pub enum XimCallbackEvent {
    XimXEvent(x11rb::protocol::Event),
    XimPreeditEvent(xproto::Window, String),
    XimCommitEvent(xproto::Window, String),
}

#[derive(Default)]
enum Context {
    #[default]
    Idle,
    // CreateIcReply has no window. Only one request may be outstanding.
    Creating(xproto::Window),
    Ready {
        window: xproto::Window,
        id: u16,
    },
}

#[derive(Default)]
pub struct XimHandler {
    method: Option<u16>,
    style: Option<InputStyle>,
    focus: Option<xproto::Window>,
    context: Context,
    spot: Option<xim::Point>,
    pub last_callback_event: Option<XimCallbackEvent>,
}

impl XimHandler {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn active_for(&self, target: xproto::Window) -> Option<(u16, u16)> {
        match self.context {
            Context::Ready { window, id } if window == target && self.focus == Some(window) => {
                Some((self.method?, id))
            }
            _ => None,
        }
    }

    fn callback_window(&self, im: u16, ic: u16) -> Option<xproto::Window> {
        self.focus
            .filter(|&window| self.active_for(window) == Some((im, ic)))
    }

    pub fn focus(
        &mut self,
        client: &mut impl Client,
        window: xproto::Window,
    ) -> Result<(), ClientError> {
        if self.focus == Some(window) {
            return Ok(());
        }
        if let Some(previous) = self.focus {
            self.blur(client, previous)?;
        }
        self.focus = Some(window);
        self.ensure_context(client)
    }

    fn ensure_context(&mut self, client: &mut impl Client) -> Result<(), ClientError> {
        let (Some(im), Some(target)) = (self.method, self.focus) else {
            return Ok(());
        };
        match self.context {
            Context::Creating(_) => return Ok(()),
            Context::Ready { window, id } if window == target => return client.set_focus(im, id),
            Context::Ready { id, .. } => {
                self.context = Context::Idle;
                client.destroy_ic(im, id)?;
            }
            Context::Idle => {}
        }
        let attributes = client
            .build_ic_attributes()
            .push(
                AttributeName::InputStyle,
                self.style.unwrap_or(InputStyle::PREEDIT_CALLBACKS),
            )
            .push(AttributeName::ClientWindow, target)
            .push(AttributeName::FocusWindow, target)
            .build();
        log::debug!(
            "XIM: creating input context after handshake and focus, negotiated style: {:?}",
            self.style
        );
        client.create_ic(im, attributes)?;
        self.context = Context::Creating(target);
        Ok(())
    }

    pub fn blur(
        &mut self,
        client: &mut impl Client,
        window: xproto::Window,
    ) -> Result<(), ClientError> {
        if self.focus != Some(window) {
            return Ok(());
        }
        let active = self.active_for(window);
        self.focus = None;
        self.spot = None;
        if let Some((im, ic)) = active {
            client.reset_ic(im, ic)?;
            client.unset_focus(im, ic)?;
        }
        Ok(())
    }

    pub fn forget(
        &mut self,
        client: &mut impl Client,
        closed: xproto::Window,
    ) -> Result<(), ClientError> {
        self.blur(client, closed)?;
        if let Context::Ready { window, id } = self.context
            && window == closed
            && let Some(im) = self.method
        {
            self.context = Context::Idle;
            client.destroy_ic(im, id)?;
        }
        Ok(())
    }

    pub fn reset(&self, client: &mut impl Client) -> Result<(), ClientError> {
        if let Some((im, ic)) = self.focus.and_then(|window| self.active_for(window)) {
            client.reset_ic(im, ic)?;
        }
        Ok(())
    }

    pub fn window_moved(&mut self, window: xproto::Window) {
        // Fcitx translates the window-relative spot to root coordinates on SetIcValues.
        if self.active_for(window).is_some() {
            self.spot = None;
        }
    }

    pub fn update_spot(
        &mut self,
        client: &mut impl Client,
        window: xproto::Window,
        spot: xim::Point,
    ) -> Result<(), ClientError> {
        if self.focus != Some(window) || self.spot.as_ref() == Some(&spot) {
            return Ok(());
        }
        let Some((im, ic)) = self.active_for(window) else {
            // The first layout can precede CreateIcReply. Keep just the latest caret position.
            self.spot = Some(spot);
            return Ok(());
        };
        let attributes = client
            .build_ic_attributes()
            .nested_list(AttributeName::PreeditAttributes, |b| {
                b.push(AttributeName::SpotLocation, &spot);
            })
            .build();
        client.set_ic_values(im, ic, attributes)?;
        self.spot = Some(spot);
        Ok(())
    }
}

impl<C: Client<XEvent = xproto::KeyPressEvent>> ClientHandler<C> for XimHandler {
    fn handle_connect(&mut self, client: &mut C) -> Result<(), ClientError> {
        client.open("C")
    }

    fn handle_open(&mut self, client: &mut C, input_method_id: u16) -> Result<(), ClientError> {
        client.get_im_values(input_method_id, &[AttributeName::QueryInputStyle])
    }

    fn handle_get_im_values(
        &mut self,
        client: &mut C,
        input_method_id: u16,
        attributes: AHashMap<AttributeName, Vec<u8>>,
    ) -> Result<(), ClientError> {
        self.method = Some(input_method_id);
        // Fcitx can display preedit in its own panel without sending PreeditDraw.
        // Prefer inline composition when offered, otherwise request a positioned panel.
        self.style = attributes
            .get(&AttributeName::QueryInputStyle)
            .and_then(|bytes| xim::read::<xim::InputStyleList>(bytes).ok())
            .and_then(|supported| {
                [
                    InputStyle::PREEDIT_CALLBACKS | InputStyle::STATUS_NOTHING,
                    InputStyle::PREEDIT_POSITION | InputStyle::STATUS_NOTHING,
                    InputStyle::PREEDIT_POSITION | InputStyle::STATUS_NONE,
                ]
                .into_iter()
                .find(|style| supported.styles.contains(style))
            });
        self.ensure_context(client)
    }

    fn handle_create_ic(
        &mut self,
        client: &mut C,
        input_method_id: u16,
        input_context_id: u16,
    ) -> Result<(), ClientError> {
        let Context::Creating(window) = self.context else {
            return Ok(());
        };
        if self.method != Some(input_method_id) {
            return Ok(());
        }
        if self.focus != Some(window) {
            // The original window lost focus or closed while the request was in flight.
            self.context = Context::Idle;
            client.destroy_ic(input_method_id, input_context_id)?;
            return self.ensure_context(client);
        }
        client.set_focus(input_method_id, input_context_id)?;
        self.context = Context::Ready {
            window,
            id: input_context_id,
        };
        if let Some(spot) = self.spot.take() {
            self.update_spot(client, window, spot)?;
        }
        Ok(())
    }

    fn handle_commit(
        &mut self,
        _client: &mut C,
        input_method_id: u16,
        input_context_id: u16,
        text: &str,
    ) -> Result<(), ClientError> {
        let Some(window) = self.callback_window(input_method_id, input_context_id) else {
            return Ok(());
        };
        self.last_callback_event =
            Some(XimCallbackEvent::XimCommitEvent(window, String::from(text)));
        Ok(())
    }

    fn handle_forward_event(
        &mut self,
        _client: &mut C,
        input_method_id: u16,
        input_context_id: u16,
        _flag: xim::ForwardEventFlag,
        xev: C::XEvent,
    ) -> Result<(), ClientError> {
        if self.callback_window(input_method_id, input_context_id) != Some(xev.event) {
            return Ok(());
        }
        match xev.response_type {
            x11rb::protocol::xproto::KEY_PRESS_EVENT => {
                self.last_callback_event = Some(XimCallbackEvent::XimXEvent(Event::KeyPress(xev)));
            }
            x11rb::protocol::xproto::KEY_RELEASE_EVENT => {
                self.last_callback_event =
                    Some(XimCallbackEvent::XimXEvent(Event::KeyRelease(xev)));
            }
            _ => {}
        }
        Ok(())
    }

    fn handle_close(&mut self, client: &mut C, _input_method_id: u16) -> Result<(), ClientError> {
        client.disconnect()
    }

    fn handle_preedit_draw(
        &mut self,
        _client: &mut C,
        input_method_id: u16,
        input_context_id: u16,
        _caret: i32,
        _chg_first: i32,
        _chg_len: i32,
        _status: xim::PreeditDrawStatus,
        preedit_string: &str,
        _feedbacks: Vec<xim::Feedback>,
    ) -> Result<(), ClientError> {
        // XIMReverse: 1, XIMPrimary: 8, XIMTertiary: 32: selected text
        // XIMUnderline: 2, XIMSecondary: 16: underlined text
        // XIMHighlight: 4: normal text
        // XIMVisibleToForward: 64, XIMVisibleToBackward: 128, XIMVisibleCenter: 256: text align position
        // XIMPrimary, XIMHighlight, XIMSecondary, XIMTertiary are not specified,
        // but interchangeable as above
        // Currently there's no way to support these.
        let Some(window) = self.callback_window(input_method_id, input_context_id) else {
            return Ok(());
        };
        self.last_callback_event = Some(XimCallbackEvent::XimPreeditEvent(
            window,
            String::from(preedit_string),
        ));
        Ok(())
    }
}
