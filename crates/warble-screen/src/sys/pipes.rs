// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! PipeWire: the picture that the desktop hands over, and the sound of a program.

use std::cell::RefCell;
use std::collections::HashMap;
use std::io::Cursor;
use std::os::fd::OwnedFd;
use std::rc::Rc;
use std::sync::{Arc, mpsc};

use pipewire as pw;
use pw::spa;
use spa::buffer::meta::{MetaVideoCrop, Metadata as _};
use spa::param::ParamType;
use spa::param::audio::{AudioFormat, AudioInfoRaw};
use spa::param::format::{FormatProperties, MediaSubtype, MediaType};
use spa::param::format_utils::parse_format;
use spa::param::video::{VideoFormat, VideoInfoRaw};
use spa::pod::serialize::PodSerializer;
use spa::pod::{Object, Pod, Property, Value};
use spa::utils::{Direction, Fraction, Rectangle, SpaTypes};

use crate::picture::Slot;
use crate::share::Hear;
use crate::{Res, say};

/// Something that runs in a PipeWire loop of its own. It ends when this is dropped.
pub struct Running {
    stop: pw::channel::Sender<()>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Runs `work` in a thread. It calls `ready` when it is set up, and then runs the loop until it is told to stop.
fn run(
    name: &str,
    work: impl FnOnce(&pw::main_loop::MainLoopRc) -> Res<Box<dyn std::any::Any>> + Send + 'static,
) -> Res<Running> {
    let (stop, stopped) = pw::channel::channel::<()>();
    let (tx, rx) = mpsc::channel();
    let thread = std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            pw::init();
            let main = match pw::main_loop::MainLoopRc::new(None) {
                Ok(m) => m,
                Err(e) => return drop(tx.send(Err(e.to_string()))),
            };
            let quit = main.clone();
            let _stop = stopped.attach(main.loop_(), move |()| quit.quit());
            match work(&main) {
                Ok(_keep) => {
                    let _ = tx.send(Ok(()));
                    main.run();
                }
                Err(e) => drop(tx.send(Err(e))),
            }
        })
        .map_err(say("PipeWire"))?;
    rx.recv().map_err(say("PipeWire"))??;
    Ok(Running { stop, thread: Some(thread) })
}

fn pod(o: Object) -> Res<Vec<u8>> {
    Ok(PodSerializer::serialize(Cursor::new(vec![]), &Value::Object(o)).map_err(|e| format!("{e:?}"))?.0.into_inner())
}

/// Puts the pictures of a stream into the slot.
pub fn watch(remote: OwnedFd, node: u32, slot: Arc<Slot>) -> Res<Running> {
    run("screen", move |main| {
        let context = pw::context::ContextRc::new(main, None).map_err(say("PipeWire"))?;
        let core = context.connect_fd_rc(remote, None).map_err(say("PipeWire"))?;
        let props = pw::properties::properties! {
            *pw::keys::MEDIA_TYPE => "Video",
            *pw::keys::MEDIA_CATEGORY => "Capture",
            *pw::keys::MEDIA_ROLE => "Screen",
        };
        let stream = pw::stream::StreamRc::new(core.clone(), "Warble", props).map_err(say("PipeWire"))?;
        let ended = slot.clone();
        let crop = pod(Object {
            type_: SpaTypes::ObjectParamMeta.as_raw(),
            id: ParamType::Meta.as_raw(),
            properties: vec![
                Property::new(spa::sys::SPA_PARAM_META_type, Value::Id(spa::utils::Id(MetaVideoCrop::META_TYPE))),
                Property::new(spa::sys::SPA_PARAM_META_size, Value::Int(size_of::<MetaVideoCrop>() as i32)),
            ],
        })?;
        let listener = stream
            .add_local_listener_with_user_data(VideoInfoRaw::default())
            .state_changed(move |_, _, _, now| {
                if let pw::stream::StreamState::Error(e) = now {
                    ended.end(e);
                } else if now == pw::stream::StreamState::Unconnected {
                    ended.end("closed");
                }
            })
            .param_changed(move |stream, info, id, param| {
                if let Some(p) = param.filter(|_| id == ParamType::Format.as_raw())
                    && matches!(parse_format(p), Ok((MediaType::Video, MediaSubtype::Raw)))
                {
                    let _ = info.parse(p);
                    if let Some(p) = Pod::from_bytes(&crop)
                        && let Err(e) = stream.update_params(&mut [p])
                    {
                        tracing::debug!("the desktop won't say which part is the window: {e}");
                    }
                }
            })
            .process(move |stream, info| {
                // Only the newest counts.
                let mut newest = None;
                while let Some(b) = stream.dequeue_buffer() {
                    newest = Some(b);
                }
                let Some(mut b) = newest else { return };
                let (w, h) = (info.size().width, info.size().height);
                // A window comes in a picture that can be as large as the screen, together with where in it the window is.
                let part = b.find_meta::<MetaVideoCrop>().map(MetaVideoCrop::meta_region).filter(|r| r.is_valid());
                let part = part.map_or((0, 0, w, h), |r| {
                    let (at, size) = (r.position(), r.size());
                    let (x, y) = (at.x.max(0) as u32, at.y.max(0) as u32);
                    (x, y, size.width.min(w.saturating_sub(x)), size.height.min(h.saturating_sub(y)))
                });
                let red_first = matches!(info.format(), VideoFormat::RGBx | VideoFormat::RGBA);
                let Some(d) = b.datas_mut().first_mut() else { return };
                let (offset, size, stride) = (d.chunk().offset(), d.chunk().size(), d.chunk().stride());
                let stride = if stride > 0 { stride as u32 } else { w * 4 };
                if size == 0 || w == 0 || h == 0 || stride < w * 4 {
                    return;
                }
                let Some(data) = d.data() else { return };
                let Some(data) = data.get(offset as usize..(offset + stride * h) as usize) else { return };
                let (x, y, wide, high) = part;
                if wide == 0 || high == 0 {
                    return;
                }
                slot.put(|s| {
                    s.red_first = red_first;
                    s.data.clear();
                    if part == (0, 0, w, h) {
                        (s.width, s.height, s.stride) = (w, h, stride);
                        s.data.extend_from_slice(data);
                    } else {
                        (s.width, s.height, s.stride) = (wide, high, wide * 4);
                        for line in data.chunks_exact(stride as usize).skip(y as usize).take(high as usize) {
                            s.data.extend_from_slice(&line[x as usize * 4..(x + wide) as usize * 4]);
                        }
                    }
                });
            })
            .register()
            .map_err(say("PipeWire"))?;
        let format = pod(spa::pod::object!(
            SpaTypes::ObjectParamFormat,
            ParamType::EnumFormat,
            spa::pod::property!(FormatProperties::MediaType, Id, MediaType::Video),
            spa::pod::property!(FormatProperties::MediaSubtype, Id, MediaSubtype::Raw),
            spa::pod::property!(
                FormatProperties::VideoFormat,
                Choice,
                Enum,
                Id,
                VideoFormat::BGRx,
                VideoFormat::BGRx,
                VideoFormat::BGRA,
                VideoFormat::RGBx,
                VideoFormat::RGBA
            ),
            spa::pod::property!(
                FormatProperties::VideoSize,
                Choice,
                Range,
                Rectangle,
                Rectangle { width: 1920, height: 1080 },
                Rectangle { width: 1, height: 1 },
                Rectangle { width: 16384, height: 16384 }
            ),
            spa::pod::property!(
                FormatProperties::VideoFramerate,
                Choice,
                Range,
                Fraction,
                Fraction { num: 60, denom: 1 },
                Fraction { num: 0, denom: 1 },
                Fraction { num: 240, denom: 1 }
            ),
        ))?;
        let mut params = [Pod::from_bytes(&format).ok_or("no format")?];
        let flags = pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS;
        stream.connect(Direction::Input, Some(node), flags, &mut params).map_err(say("PipeWire"))?;
        Ok(Box::new((listener, stream, core, context)))
    })
}

/// Whose sound it is to be.
#[derive(Clone, Copy, Debug)]
pub enum From {
    /// A program and everything it started.
    Program(u32),
    /// Everything but Warble.
    All,
}

impl From {
    fn takes(self, pid: Option<u32>, app: &str) -> bool {
        let own = std::process::id();
        match self {
            Self::All => pid != Some(own) && app != "Warble",
            Self::Program(p) => pid.is_some_and(|x| x != own && (x == p || is_below(x, p) || same_game(x, p))),
        }
    }
}

fn is_below(mut pid: u32, of: u32) -> bool {
    for _ in 0..20 {
        if pid == of {
            return true;
        }
        let Ok(s) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else { return false };
        // The name of the program is in brackets and may hold anything.
        let above = s.rsplit(')').next().and_then(|s| s.split_whitespace().nth(1)).and_then(|p| p.parse().ok());
        match above {
            Some(p) if p > 1 => pid = p,
            _ => return false,
        }
    }
    false
}

/// The number that Steam gives a game, which all of its programs share.
pub fn steam_game(pid: u32) -> Option<Vec<u8>> {
    let env = std::fs::read(format!("/proc/{pid}/environ")).ok()?;
    let id = env.split(|b| *b == 0).find_map(|v| v.strip_prefix(b"SteamAppId="))?;
    (!id.is_empty() && id != b"0").then(|| id.to_vec())
}

fn same_game(a: u32, b: u32) -> bool {
    steam_game(a).is_some_and(|x| steam_game(b) == Some(x))
}

/// A program that is connected to PipeWire.
struct Client {
    /// Which process it is, and what it calls itself. That takes a moment to find out.
    is: Option<(Option<u32>, String)>,
    _watch: Option<(pw::client::ClientListener, pw::client::Client)>,
}

/// Something that plays.
struct Node {
    client: Option<u32>,
    pid: Option<u32>,
    name: String,
}

struct Graph {
    from: From,
    nodes: HashMap<u32, Node>,
    /// Outputs: which node each belongs to, and which side it is.
    outs: HashMap<u32, (u32, String)>,
    /// Our own two inputs.
    ins: HashMap<u32, (u32, String)>,
    links: HashMap<(u32, u32), pw::link::Link>,
    clients: HashMap<u32, Client>,
}

/// Which process it is. A program that uses the older PulseAudio isn't connected itself, but through a server that comes
/// with PipeWire. Only what the program says about itself is right then. In a sandbox it is the other way around.
fn process(p: &spa::utils::dict::DictRef) -> Option<u32> {
    let number = |k: &str| p.get(k).and_then(|v| v.parse::<u32>().ok());
    let says = number("application.process.id");
    let is = number("pipewire.sec.pid").filter(|pid| {
        let name = std::fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default();
        says.is_none() || !name.trim().is_empty() && !name.contains("pulse")
    });
    is.or(says)
}

/// Sends the sound of some programs on, while they still play it themselves.
pub fn listen(from: From, mut hear: Hear) -> Res<Running> {
    run("sound", move |main| {
        let context = pw::context::ContextRc::new(main, None).map_err(say("PipeWire"))?;
        let core = context.connect_rc(None).map_err(say("PipeWire"))?;
        let registry = core.get_registry_rc().map_err(say("PipeWire"))?;
        let props = pw::properties::properties! {
            *pw::keys::MEDIA_TYPE => "Audio",
            *pw::keys::MEDIA_CATEGORY => "Capture",
            *pw::keys::MEDIA_ROLE => "Screen",
            *pw::keys::NODE_NAME => "warble-share",
            *pw::keys::NODE_DESCRIPTION => "Warble",
            *pw::keys::NODE_AUTOCONNECT => "false",
            *pw::keys::NODE_ALWAYS_PROCESS => "true",
        };
        let stream = pw::stream::StreamRc::new(core.clone(), "Warble", props).map_err(say("PipeWire"))?;
        let graph = Rc::new(RefCell::new(Graph::new(from)));
        let mut pcm: Vec<f32> = vec![];
        let (g, c) = (graph.clone(), core.clone());
        let sound = stream
            .add_local_listener_with_user_data(())
            // The ports may all be there before the stream knows its own number.
            .state_changed(move |stream, (), _, _| g.borrow_mut().connect(stream.node_id(), &c))
            .process(move |stream, ()| {
                while let Some(mut b) = stream.dequeue_buffer() {
                    let Some(d) = b.datas_mut().first_mut() else { continue };
                    let (from, len) = (d.chunk().offset() as usize, d.chunk().size() as usize);
                    let Some(data) = d.data().and_then(|d| d.get(from..from + len)) else { continue };
                    pcm.clear();
                    pcm.extend(data.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])));
                    hear.push(&pcm);
                }
            })
            .register()
            .map_err(say("PipeWire"))?;
        let mut info = AudioInfoRaw::new();
        info.set_format(AudioFormat::F32LE);
        info.set_rate(48000);
        info.set_channels(2);
        let mut position = [0; spa::param::audio::MAX_CHANNELS];
        (position[0], position[1]) = (spa::sys::SPA_AUDIO_CHANNEL_FL, spa::sys::SPA_AUDIO_CHANNEL_FR);
        info.set_position(position);
        let format = pod(Object {
            type_: SpaTypes::ObjectParamFormat.as_raw(),
            id: ParamType::EnumFormat.as_raw(),
            properties: info.into(),
        })?;
        let mut params = [Pod::from_bytes(&format).ok_or("no format")?];
        let flags = pw::stream::StreamFlags::MAP_BUFFERS;
        stream.connect(Direction::Input, None, flags, &mut params).map_err(say("PipeWire"))?;

        let (g, s, c) = (graph.clone(), stream.clone(), core.clone());
        let (gone, all) = (graph.clone(), registry.clone());
        let look = registry
            .add_listener_local()
            .global(move |o| {
                let Some(p) = o.props else { return };
                let me = Rc::downgrade(&g);
                let g = &mut *g.borrow_mut();
                let number = |k: &str| p.get(k).and_then(|v| v.parse::<u32>().ok());
                let name = p.get("application.name").unwrap_or_default().to_string();
                match o.type_ {
                    pw::types::ObjectType::Client => {
                        // Only the answer to this holds everything that a program says about itself.
                        let (id, s, c) = (o.id, s.clone(), c.clone());
                        let told = move |i: &pw::client::ClientInfoRef| {
                            let (Some(g), Some(p)) = (me.upgrade(), i.props()) else { return };
                            let g = &mut *g.borrow_mut();
                            if let Some(one) = g.clients.get_mut(&id) {
                                one.is = Some((process(p), p.get("application.name").unwrap_or_default().to_string()));
                                g.connect(s.node_id(), &c);
                            }
                        };
                        let watch = all.bind::<pw::client::Client, _>(o);
                        let watch = watch.map(|w| (w.add_listener_local().info(told).register(), w));
                        let watch = watch.map_err(|e| tracing::debug!("a program in PipeWire: {e}")).ok();
                        // Without an answer to wait for, this has to do.
                        let is = watch.is_none().then(|| (process(p), name));
                        g.clients.insert(o.id, Client { is, _watch: watch });
                    }
                    pw::types::ObjectType::Node if p.get("media.class") == Some("Stream/Output/Audio") => {
                        let (client, pid) = (number("client.id"), number("application.process.id"));
                        g.nodes.insert(o.id, Node { client, pid, name });
                    }
                    pw::types::ObjectType::Port => {
                        let Some(node) = number("node.id") else { return };
                        let side = p.get("audio.channel").unwrap_or("MONO").to_string();
                        if p.get("port.direction") == Some("out") {
                            g.outs.insert(o.id, (node, side));
                        } else {
                            g.ins.insert(o.id, (node, side));
                        }
                    }
                    _ => return,
                }
                g.connect(s.node_id(), &c);
            })
            .global_remove(move |id| {
                let g = &mut *gone.borrow_mut();
                g.nodes.remove(&id);
                g.clients.remove(&id);
                if g.outs.remove(&id).is_some() || g.ins.remove(&id).is_some() {
                    g.links.retain(|(a, b), _| *a != id && *b != id);
                }
            })
            .register();
        Ok(Box::new((look, sound, graph, registry, stream, core, context)))
    })
}

impl Graph {
    fn new(from: From) -> Self {
        let (nodes, outs, ins) = Default::default();
        Self { from, nodes, outs, ins, links: HashMap::new(), clients: HashMap::new() }
    }

    /// Whether the sound of a node is to go along. While it isn't known whose it is, it doesn't.
    fn takes(&self, node: u32) -> bool {
        let Some(n) = self.nodes.get(&node) else { return false };
        match n.client.and_then(|c| self.clients.get(&c)) {
            Some(Client { is: None, .. }) => false,
            Some(Client { is: Some((pid, app)), .. }) => {
                self.from.takes(n.pid.or(*pid), if n.name.is_empty() { app } else { &n.name })
            }
            None => self.from.takes(n.pid, &n.name),
        }
    }

    fn connect(&mut self, own: u32, core: &pw::core::CoreRc) {
        for (out, (node, side)) in &self.outs {
            if !self.takes(*node) {
                continue;
            }
            for (into, (to, ear)) in &self.ins {
                let left = side.ends_with('L') || side.ends_with("LC");
                let right = side.ends_with('R') || side.ends_with("RC");
                let fits = if ear == "FL" { !right } else { !left };
                if *to != own || !fits || self.links.contains_key(&(*out, *into)) {
                    continue;
                }
                let props = pw::properties::properties! {
                    "link.output.port" => out.to_string(),
                    "link.input.port" => into.to_string(),
                    "link.output.node" => node.to_string(),
                    "link.input.node" => to.to_string(),
                    "object.linger" => "false",
                };
                match core.create_object::<pw::link::Link>("link-factory", &props) {
                    Ok(l) => drop(self.links.insert((*out, *into), l)),
                    Err(e) => tracing::debug!("a link: {e}"),
                }
            }
        }
    }
}
