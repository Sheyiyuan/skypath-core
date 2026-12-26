use crate::{Input, ScreenRect};
use futures_util::StreamExt;
use reis::{
    ei,
    event::{Connection, Device, DeviceCapability as Cap, EiEvent, Region},
};
use std::{
    cell::RefCell,
    os::{fd::OwnedFd, unix::net::UnixStream},
    rc::Rc,
    time::Duration,
};
use tokio::task::JoinHandle;

pub struct Eis {
    connection: Connection,
    devices: Rc<RefCell<Vec<Device>>>,
    events: JoinHandle<()>,
}

fn micros() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: ts is a valid writable timespec for the duration of the call.
    unsafe {
        libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts);
    }
    ts.tv_sec as u64 * 1_000_000 + ts.tv_nsec as u64 / 1000
}

fn mapped(r: &Region, screen: ScreenRect, id: Option<&str>, x: i32, y: i32) -> Option<(f32, f32)> {
    let matches = match (id, r.mapping_id.as_deref()) {
        (Some(a), Some(b)) => a == b,
        _ => {
            screen.x == r.x as i32
                && screen.y == r.y as i32
                && screen.width == r.width
                && screen.height == r.height
        }
    };
    if !matches || !screen.contains(x, y) || r.width == 0 || r.height == 0 {
        return None;
    }
    // Both endpoints describe logical rectangles. The ratio already accounts
    // for scale. Multiplying by the advertised physical scale again is wrong.
    let axis = |delta: u32, span: u32, base: u32, size: u32| {
        (base as f64 + (delta as f64 + 0.5) * size as f64 / span as f64) as f32
    };
    Some((
        axis(x.abs_diff(screen.x), screen.width, r.x, r.width),
        axis(y.abs_diff(screen.y), screen.height, r.y, r.height),
    ))
}

impl Eis {
    pub async fn connect(fd: OwnedFd) -> Option<Self> {
        let context = ei::Context::new(UnixStream::from(fd)).ok()?;
        let (connection, mut stream) = context
            .handshake_tokio("skypath", ei::handshake::ContextType::Sender)
            .await
            .ok()?;
        let devices = Rc::new(RefCell::new(Vec::<Device>::new()));
        let ready = devices.clone();
        let conn = connection.clone();
        let events = tokio::task::spawn_local(async move {
            let mut sequence = 0u32;
            while let Some(Ok(event)) = stream.next().await {
                match event {
                    EiEvent::SeatAdded(e) => e.seat.bind_capabilities(
                        Cap::PointerAbsolute
                            | Cap::Button
                            | Cap::Scroll
                            | Cap::Keyboard
                            | Cap::Text,
                    ),
                    EiEvent::DeviceResumed(e) => {
                        sequence = sequence.wrapping_add(1);
                        e.device.device().start_emulating(conn.serial(), sequence);
                        ready.borrow_mut().push(e.device);
                    }
                    EiEvent::DeviceRemoved(e) => ready.borrow_mut().retain(|d| *d != e.device),
                    EiEvent::DevicePaused(e) => ready.borrow_mut().retain(|d| *d != e.device),
                    EiEvent::SeatRemoved(e) => ready.borrow_mut().retain(|d| d.seat() != &e.seat),
                    EiEvent::Disconnected(_) => break,
                    _ => (),
                }
                if conn.flush().is_err() {
                    break;
                }
            }
            ready.borrow_mut().clear();
        });
        let eis = Self {
            connection,
            devices,
            events,
        };
        // Give the compositor a chance to finish the bind/resume exchange.
        for _ in 0..50 {
            if eis.events.is_finished() {
                return None;
            }
            if [Cap::PointerAbsolute, Cap::Button, Cap::Keyboard]
                .iter()
                .all(|c| eis.devices.borrow().iter().any(|d| d.has_capability(*c)))
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        Some(eis)
    }

    pub fn connected(&self) -> bool {
        !self.events.is_finished()
    }

    pub fn supports(&self, input: Input, target: Option<(ScreenRect, Option<&str>)>) -> bool {
        self.connected()
            && self.devices.borrow().iter().any(|d| match input {
                Input::Move(x, y) => {
                    d.has_capability(Cap::PointerAbsolute)
                        && target.is_some_and(|(rect, id)| {
                            d.regions()
                                .iter()
                                .any(|r| mapped(r, rect, id, x, y).is_some())
                        })
                }
                Input::Button(..) => d.has_capability(Cap::Button),
                Input::Wheel(..) => d.has_capability(Cap::Scroll),
                Input::Key(..) => d.has_capability(Cap::Keyboard),
                Input::Keysym(..) => d.has_capability(Cap::Text),
            })
    }

    pub fn send(&self, input: Input, target: Option<(ScreenRect, Option<&str>)>) -> bool {
        if self.events.is_finished() {
            return false;
        }
        use ei::{button::ButtonState, keyboard::KeyState};
        let state = |down| {
            if down {
                KeyState::Press
            } else {
                KeyState::Released
            }
        };
        for d in self.devices.borrow().iter() {
            match input {
                Input::Move(x, y) => {
                    let Some(pointer) = d.interface::<ei::PointerAbsolute>() else {
                        continue;
                    };
                    let Some((rect, id)) = target else {
                        return false;
                    };
                    let Some((px, py)) = d.regions().iter().find_map(|r| mapped(r, rect, id, x, y))
                    else {
                        continue;
                    };
                    pointer.motion_absolute(px, py);
                }
                Input::Button(b, down) => {
                    let Some(button) = d.interface::<ei::Button>() else {
                        continue;
                    };
                    button.button(
                        b as u32,
                        if down {
                            ButtonState::Press
                        } else {
                            ButtonState::Released
                        },
                    );
                }
                Input::Wheel(down, right) => {
                    let Some(scroll) = d.interface::<ei::Scroll>() else {
                        continue;
                    };
                    scroll.scroll_discrete(right.saturating_mul(120), down.saturating_mul(120));
                }
                Input::Key(code, down) => {
                    let Some(keyboard) = d.interface::<ei::Keyboard>() else {
                        continue;
                    };
                    keyboard.key(code.into(), state(down));
                }
                Input::Keysym(symbol, down) => {
                    let Some(text) = d.interface::<ei::Text>() else {
                        continue;
                    };
                    text.keysym(symbol, state(down));
                }
            }
            d.device().frame(self.connection.serial(), micros());
            if self.connection.flush().is_ok() {
                return true;
            }
            self.events.abort();
            return false;
        }
        false
    }
}
impl Drop for Eis {
    fn drop(&mut self) {
        self.events.abort();
        for d in self.devices.borrow().iter() {
            d.device().stop_emulating(self.connection.serial());
        }
        let _ = self.connection.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fractional_scale_and_negative_origin() {
        let r = Region {
            x: 1920,
            y: 0,
            width: 1536,
            height: 864,
            scale: 1.25,
            mapping_id: Some("right".into()),
        };
        let screen = ScreenRect {
            x: -1920,
            y: 0,
            width: 1920,
            height: 1080,
        };
        let (x, y) = mapped(&r, screen, Some("right"), -960, 540).unwrap();
        assert!((x - 2688.4).abs() < 0.01 && (y - 432.4).abs() < 0.01);
        assert!(mapped(&r, screen, Some("left"), -960, 540).is_none());
        assert!(mapped(&r, screen, None, -960, 540).is_none());
    }
}

#[cfg(test)]
mod loopback {
    use super::*;
    use crate::MouseButton;
    use reis::{
        PendingRequestResult, eis,
        handshake::EisHandshaker,
        request::{EisRequest, EisRequestConverter},
    };

    async fn serve(socket: UnixStream) {
        let context = eis::Context::new(socket).unwrap();
        let mut handshake = EisHandshaker::new(&context, 1);
        let mut converter: Option<EisRequestConverter> = None;
        let mut observed = Vec::new();
        let capabilities = Cap::PointerAbsolute | Cap::Keyboard | Cap::Button | Cap::Scroll;
        loop {
            context.read().unwrap();
            while let Some(request) = context.pending_request() {
                let PendingRequestResult::Request(request) = request else {
                    panic!("unexpected EIS data")
                };
                let Some(c) = &mut converter else {
                    if let Some(response) = handshake.handle_request(request).unwrap() {
                        assert_eq!(response.name.as_deref(), Some("skypath"));
                        let c = EisRequestConverter::new(&context, response, 1);
                        let _ = c.handle().add_seat(Some("test"), capabilities);
                        converter = Some(c);
                    }
                    continue;
                };
                c.handle_request(request).unwrap();
                while let Some(request) = c.next_request() {
                    match request {
                        EisRequest::Bind(bind) => {
                            assert_eq!(bind.capabilities, capabilities);
                            let device = bind.seat.add_device(
                                Some("test"),
                                eis::device::DeviceType::Virtual,
                                capabilities,
                                |d| {
                                    d.device().region_mapping_id("panel");
                                    d.device().region(50, 20, 800, 600, 1.25);
                                },
                            );
                            device.resumed();
                        }
                        EisRequest::PointerMotionAbsolute(p) => {
                            assert_eq!((p.dx_absolute, p.dy_absolute), (60.5, 40.5));
                            observed.push("move")
                        }
                        EisRequest::KeyboardKey(k) => {
                            assert_eq!(k.key, 29);
                            observed.push("key")
                        }
                        EisRequest::Button(b) => {
                            assert_eq!(b.button, 0x110);
                            observed.push("button")
                        }
                        EisRequest::ScrollDiscrete(s) => {
                            assert_eq!((s.discrete_dx, s.discrete_dy), (-120, 240));
                            observed.push("wheel");
                        }
                        EisRequest::DeviceStopEmulating(_) => {
                            assert_eq!(observed, ["move", "key", "button", "wheel"]);
                            return;
                        }
                        _ => (),
                    }
                }
            }
            context.flush().unwrap();
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }

    #[tokio::test]
    async fn sender_negotiates_regions_and_frames() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let (client, server) = UnixStream::pair().unwrap();
                let sender = async {
                    let eis = Eis::connect(client.into()).await.unwrap();
                    let display = ScreenRect {
                        x: -800,
                        y: 0,
                        width: 800,
                        height: 600,
                    };
                    assert!(eis.send(Input::Move(-790, 20), Some((display, Some("panel")))));
                    assert!(eis.send(Input::Key(29, true), None));
                    assert!(eis.send(Input::Button(MouseButton::Left, true), None));
                    assert!(eis.send(Input::Wheel(2, -1), None));
                    assert!(!eis.send(Input::Keysym(97, true), None));
                };
                tokio::time::timeout(Duration::from_secs(2), async {
                    tokio::join!(serve(server), sender)
                })
                .await
                .unwrap();
            })
            .await
    }
}
