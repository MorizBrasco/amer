// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! The screen: what the engine shows goes into the buffer its window shows next (`docs/PC_RENDER.md`, "Present").
//!
//! The engine presents its picture and, in most modes, a second one over it: the interface, in a size of its own, its colours multiplied by how
//! much they cover. The console's display lays one over the other. Here a draw does, straight into the swap chain's buffer, when the engine's
//! thread that feeds the queues comes to the present: what drew the pictures is on its way by then, on the same queue, and it is certain which
//! buffer is next.
//!
//! The buffer has the picture's size, or one of its own: then the draw makes the picture as large as there is room for ([`output`]).
//!
//! Over both lie the panels of ours that are open ([`crate::panels`]): the draw reads their texels from ordinary memory, as they were painted.
//!
//! Pictures may be shown between the engine's ([`between`]). Then a frame's are finished here and wait, and a thread shows them ([`show_in_time`]).
//!
//! The window is the engine's own ([`crate::system`] makes it); [`frames`] counts what it shows, and [`pictures`] of it are for whoever asks.
use std::collections::BTreeMap;
use std::mem::ManuallyDrop;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Instant;

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_TIME_CRITICAL};
use windows::core::{BOOL, Interface};

use super::between::{self, Apart, Between, Kept, Newest, Sizes, Steps, Waiting};
use super::output::{self, Output, Place};
use super::slow::{self, On};
use super::submit::lock;
use super::textures::{Tex, Textures};
use super::way::Ways;
use super::{framegen, frames, grade, pace, pictures, reflex, streamline, xefg};
use crate::d3d::err;
use crate::panels::Pane;
use crate::system::{self, window};
use crate::title::get;

/// Buffers of the window: 3 natively (one shown, one waiting, one drawn), 4 with XeSS FG active
/// (matching Tequila v0.8.2 `screen.rs:80-82`, overrideable via `LARP_SWAP_BUFFERS=2..4`).
const BUFFERS: u32 = 3;

fn swap_buffers(xefg_active: bool) -> u32 {
    std::env::var("LARP_SWAP_BUFFERS")
        .ok()
        .and_then(|v| v.trim().parse::<u32>().ok())
        .map_or(if xefg_active { 4 } else { BUFFERS }, |n| n.clamp(2, 4))
}
/// Presents the card may not be through with. The next one waits.
const IN_THE_AIR: usize = 8;
/// Pictures they may draw.
const SLOTS: u32 = (IN_THE_AIR * (between::MOST + 1)) as u32;
const CORNER: &[u8] = include_bytes!("../../shaders/screen_corner.dxil");
const TEXEL: &[u8] = include_bytes!("../../shaders/screen_texel.dxil");
const SCALED: &[u8] = include_bytes!("../../shaders/screen_scaled.dxil");
const PANE: &[u8] = include_bytes!("../../shaders/screen_pane.dxil");

/// One of the pictures of a present, as the engine describes it. (Each covers the whole screen: it asks for nothing else.)
#[repr(C)]
pub(crate) struct Plane {
    token: u64,
    count: u32,
    resources: *const usize,
    part: [usize; 2],
    colours: u32,
    rest: [u32; 7],
}
const _: () = assert!(size_of::<Plane>() == 72);
/// The colours of a picture for a screen in HDR (`DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020`).
const BRIGHT: u32 = 12;

/// Somebody who wants to have what the window shows.
pub(crate) trait Shots: Send {
    fn wants(&self, frame: u64) -> bool;
    fn take(&self, frame: u64, shot: Shot);
}

/// What the window showed.
pub(crate) struct Shot {
    pub(crate) size: [u32; 2],
    pub(crate) format: DXGI_FORMAT,
    /// From one row to the next.
    pub(crate) pitch: usize,
    pub(crate) rows: Vec<u8>,
    /// As [`Laid::white`].
    pub(crate) white: f32,
}

pub(crate) struct Screen(Arc<Mutex<State>>);

struct State {
    device: ID3D12Device,
    queue: ID3D12CommandQueue,
    textures: Arc<Textures>,
    shots: Box<dyn Shots>,
    /// The window for pictures of a size, once there is one.
    window: fn([u32; 2]) -> Option<usize>,
    /// What of ours lies over what the window shows, which has a size.
    over: fn([u32; 2]) -> Vec<Arc<Pane>>,
    /// What its buffers are to be as large as.
    output: fn() -> Output,
    sheets: Vec<Sheet>,
    pass: Pass,
    air: Air,
    /// For frame generation.
    bare: Option<framegen::Bare>,
    /// Who makes pictures that are shown between the engine's.
    between: Box<dyn Between>,
    /// That cannot be done here, and is not tried again.
    refused: bool,
    /// While it is done.
    apart: Option<Apart>,
    /// Shows them, and is told when there is something to show, or nothing any more. ([`show_in_time`] tells who waits for room.)
    thread: Option<JoinHandle<()>>,
    told: Arc<Condvar>,
    ends: bool,
    chain: Option<Chain>,
    /// The window is gone, and the run ends.
    lost: bool,
    shown: u64,
    covered: u64,
    microseconds: u64,
    whys: BTreeMap<String, u64>,
    /// What was shown of frames that waited: which frame, which of its pictures, when.
    #[cfg(test)]
    order: Vec<(u64, usize, Instant)>,
}

impl Screen {
    /// `queue`: the one the engine's graphics lists run on.
    pub(crate) fn new(
        device: &ID3D12Device,
        queue: ID3D12CommandQueue,
        textures: Arc<Textures>,
        shots: Box<dyn Shots>,
        window: fn([u32; 2]) -> Option<usize>,
        over: fn([u32; 2]) -> Vec<Arc<Pane>>,
    ) -> Result<Screen, String> {
        Ok(Screen(Arc::new(Mutex::new(State {
            device: device.clone(),
            queue,
            textures,
            shots,
            window,
            over,
            output: output::wanted,
            sheets: Vec::new(),
            pass: Pass::new(device)?,
            air: Air::new(device)?,
            bare: None,
            between: between::wanted(),
            refused: false,
            apart: None,
            thread: None,
            told: Arc::default(),
            ends: false,
            chain: None,
            lost: false,
            shown: 0,
            covered: 0,
            microseconds: 0,
            whys: BTreeMap::new(),
            #[cfg(test)]
            order: Vec::new(),
        }))))
    }

    /// The engine shows a frame of `count` pictures.
    ///
    /// # Safety
    /// So many of them are at `first`, as the engine describes them. What draws them was given to the queue.
    pub(crate) unsafe fn show(&self, count: u32, first: *const Plane) {
        let mut s = lock(&self.0);
        if s.lost || count == 0 || first.is_null() {
            return;
        }
        let began = Instant::now();
        let told = s.told.clone();
        // (So many frames wait to be shown already. Without this the engine would wait in the window's present for the same.)
        while s.apart.as_ref().is_some_and(|a| a.waiting.len() >= between::FRAMES) && !s.lost {
            s = told.wait(s).unwrap_or_else(PoisonError::into_inner);
        }
        // SAFETY: the caller's.
        let done = s.show(unsafe { std::slice::from_raw_parts(first, count as usize) });
        s.microseconds += began.elapsed().as_micros() as u64;
        slow::spent(On::Screen, began.elapsed());
        s.heard(done);
        if s.apart.is_some() && s.thread.is_none() {
            let state = self.0.clone();
            match std::thread::Builder::new().name("pc-between".into()).spawn(move || show_in_time(&state)) {
                Ok(thread) => s.thread = Some(thread),
                Err(e) => {
                    note(&mut s.whys, format!("a thread for pictures between the engine's: {e}"));
                    s.refused = true;
                }
            }
        }
        drop(s);
        // Sleep outside `Screen` mutex only on static menus/loading screens (`LARP_MENU_FPS_CAP=60`).
        super::menucap::after_present(frames::drawn());
    }

    pub(crate) fn line(&self) -> String {
        let mut s = lock(&self.0);
        let between = s.apart.as_mut().map_or(String::new(), Apart::line);
        let chain = s.chain.as_ref().map_or("no window yet".into(), |c| {
            let white = if c.white > 0.0 { format!(", in HDR with white at {} nits", c.white) } else { String::new() };
            let free = if c.tears { ", not held by the screen's refresh" } else { "" };
            format!("{}{free}{white}", c.shows())
        });
        format!(
            "screen: {} frames shown, {} with something laid over the picture ({chain}){between}; {:.1} ms in that; {} lists; not shown: {:?}",
            s.shown,
            s.covered,
            s.microseconds as f64 / 1000.0,
            s.air.all.len(),
            s.whys
        )
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        let thread = {
            let mut s = lock(&self.0);
            s.ends = true;
            s.told.notify_all();
            s.thread.take()
        };
        // (It has a part in the state as long as it runs.)
        let _ = thread.map(JoinHandle::join);
    }
}

/// Shows what waits, each picture at its time, until the screen ends. Nobody holds the state while this one waits.
fn show_in_time(state: &Mutex<State>) {
    // SAFETY: this thread's own rank.
    let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL) };
    let mut steps = Steps::default();
    let mut s = lock(state);
    let told = s.told.clone();
    while !s.ends {
        let Some(&Waiting { pictures, made, .. }) = s.first() else {
            s = told.wait(s).unwrap_or_else(PoisonError::into_inner);
            continue;
        };
        let fence = s.air.fence.clone();
        drop(s);
        let there = wait(&fence, made);
        let began = Instant::now();
        let step = steps.next(began, pictures);
        for k in 0..pictures {
            if k > 0 && !lock(state).behind() {
                pace::sleep((began + step * k as u32).saturating_duration_since(Instant::now()));
            }
            let mut s = lock(state);
            if s.first().is_none_or(|w| w.made != made) {
                // (The engine's side did not wait for it: other buffers, or the end.)
                break;
            }
            if k + 1 < pictures && s.behind() {
                s.apart.iter_mut().for_each(|a| a.let_go += 1);
                continue;
            }
            // (Also if the card is gone: a frame that stays the first would be waited for again and again.)
            let done = s.show_waiting(k);
            s.heard(there.clone().and(done));
        }
        s = lock(state);
    }
}

/// Something was not shown. The log has it once.
fn note(whys: &mut BTreeMap<String, u64>, why: String) {
    if !whys.contains_key(&why) {
        tracing::warn!("PC renderer: not shown: {why}");
    }
    *whys.entry(why).or_default() += 1;
}

/// The formats a window shows, without what they say of how colours are kept: what the display is given is what lies in the texture.
fn shown_as(format: u32) -> Option<DXGI_FORMAT> {
    Some(match format {
        27..=29 => DXGI_FORMAT_R8G8B8A8_UNORM,
        87 | 90 | 91 => DXGI_FORMAT_B8G8R8A8_UNORM,
        23 | 24 => DXGI_FORMAT_R10G10B10A2_UNORM,
        9 | 10 => DXGI_FORMAT_R16G16B16A16_FLOAT,
        _ => return None,
    })
}

impl State {
    fn heard(&mut self, done: Result<(), String>) {
        let Err(why) = done else { return };
        // (A device that is gone does not come back.)
        // SAFETY: a plain query.
        if unsafe { self.device.GetDeviceRemovedReason() }.is_err() {
            system::lost(&format!("a present: {why}{}", super::crash::told(&self.device)));
        }
        note(&mut self.whys, why);
    }

    fn show(&mut self, planes: &[Plane]) -> Result<(), String> {
        let mut follows = self.apart.as_mut().is_some_and(|a| std::mem::take(&mut a.follows));
        let each = if self.refused { 0 } else { self.between.each().min(between::MOST) };
        if (each > 0) != self.apart.is_some() {
            self.turn(each > 0)?;
        }
        let frame = frames::so_far() + 1 + self.apart.as_ref().map_or(0, |a| a.waiting.len() as u64);
        // The picture is the one for a bright screen, if there is one (it comes second then); else the first.
        let under = planes.iter().position(|p| p.colours == BRIGHT).unwrap_or(0);
        let texture = |p: &Plane| -> Result<(Arc<Tex>, DXGI_FORMAT), String> {
            if p.count == 0 || p.resources.is_null() {
                return Err("a present without a picture".into());
            }
            // SAFETY: the engine's array of as many resources.
            let object = unsafe { get::<usize>(p.resources as usize) };
            let tex = self.textures.get(object).ok_or("nothing was drawn into its picture")?;
            self.textures.shared.until(&tex, u32::MAX);
            let format = shown_as(tex.format).ok_or_else(|| format!("no window shows format {}", tex.format))?;
            Ok((tex, format))
        };
        let (picture, format) = texture(&planes[under])?;
        let shows = if super::bright::white() > 0.0 { super::bright::FORMAT } else { format };
        // (More than one over the picture never comes.)
        let over = planes.iter().enumerate().find(|&(i, _)| i != under).map(|(_, p)| texture(p).map(|(t, f)| (t, f, p.colours == BRIGHT))).transpose()?;
        let (pw, ph) = picture.actual_size();
        let drawn = [pw as u32, ph];
        let sized = |window| (self.output)().size(drawn, window::inside(window));
        let window = match &self.chain {
            Some(chain) => chain.window,
            None => {
                let window = (self.window)(drawn).ok_or("there is no window")?;
                let (queue, alone) = self.apart.as_ref().map_or((&self.queue, true), |a| (&a.queue, false));
                self.chain = Some(Chain::new(&self.device, (queue, alone), window, sized(window).unwrap_or(drawn), drawn, shows)?);
                window
            }
        };
        if !window::lives(window) {
            self.lost = true;
            system::end("its window is gone");
            return Ok(());
        }
        let chain = self.chain.as_ref().ok_or("there is no window")?;
        // (One that has none, since it did not get its buffers, cannot keep it.)
        let size = sized(window).unwrap_or(if chain.targets.is_empty() { drawn } else { chain.size });
        if (chain.size, chain.format) != (size, shows) {
            self.flush()?;
            self.settle()?;
            xefg::resizing(&self.queue);
            self.chain.as_mut().ok_or("there is no window")?.change(&self.device, size, drawn, shows)?;
        }
        if self.apart.is_some() {
            match self.keep(Sizes { window: size, drawn, drawn_format: format, window_format: shows, each }) {
                Ok(as_before) => follows &= as_before,
                Err(why) => {
                    // (A frame with nothing between is better than none.)
                    note(&mut self.whys, why);
                    self.refused = true;
                    return self.show(planes);
                }
            }
        }
        let chain = self.chain.as_mut().ok_or("there is no window")?;
        chain.of(drawn);
        let white = if chain.white > 0.0 { super::bright::white() } else { 0.0 };
        let laid = Laid {
            under: Part { texture: &picture.resource, format, bright: planes[under].colours == BRIGHT },
            over: over.as_ref().map(|(t, f, bright)| Part { texture: &t.resource, format: *f, bright: *bright }),
            white,
            place: output::place(drawn, size),
            scaled: drawn != size,
        };
        let n = self.air.open(&self.device)?;
        let list = self.air.all[n].list.clone();
        let panes = (self.over)(size);
        let shot = self.shots.wants(frame);
        let number = reflex::present();
        let inputs = framegen::take();
        // For XeSS FG (`UI_MODE_BACKBUFFER_HUDLESS`), always render a HUD-less frame (even when `over` is absent,
        // because our FPS/stat `panes` overlay may still be drawn onto the back buffer).
        let bare = if self.apart.is_none() && framegen::on() && inputs.is_some() && (over.is_some() || xefg::presents() || (streamline::ready() && !panes.is_empty())) {
            framegen::Bare::next(&mut self.bare, &self.device, size, shows).map_err(|why| note(&mut self.whys, why)).ok()
        } else {
            None
        };
        // SAFETY: an open list of ours; the buffer, the pictures (kept with the list) and the panels' sheets live until it has run.
        let (read, pictures) = unsafe {
            if self.apart.is_some() {
                let newest = Newest {
                    picture: &picture.resource,
                    size: drawn,
                    format,
                    bright: laid.under.bright,
                    follows,
                    inputs: inputs.as_ref(),
                    swap_chain: chain.swap.as_raw(),
                };
                self.finish(&list, n, &newest, &laid, &panes, shot)?
            } else {
                let turn = chain.swap.GetCurrentBackBufferIndex() as usize;
                let (buffer, view) = chain.targets[turn].clone();
                if let Some(bare) = &bare {
                    framegen::Bare::begins(&list, &bare.texture);
                    self.pass.draw(&self.device, &list, (n + IN_THE_AIR) as u32, bare.view, size, shows, &Laid { over: None, ..laid })?;
                    framegen::Bare::ends(&list, &bare.texture);
                }
                // Tag XeSS FG resources BEFORE transitioning/drawing into the swapchain backbuffer
                // (matches Tequila v0.8.2 `screen.rs:608` and Track 1 `host.rs:19882`).
                if xefg::presents() {
                    framegen::tag_xefg(&list, inputs.as_ref(), bare.as_ref().map(|b| &b.texture), size);
                }
                barrier(&list, &buffer, Use::Shown, Use::Target);
                self.lay(&list, n, view, (size, shows), &laid, &panes)?;
                let mut now = Use::Target;
                let read = if shot {
                    barrier(&list, &buffer, now, Use::CopiedFrom);
                    now = Use::CopiedFrom;
                    for_a_file(&self.device, &list, &buffer, &mut self.whys)
                } else {
                    None
                };
                barrier(&list, &buffer, now, Use::Shown);
                (read, 1)
            }
        };
        let white = laid.white;
        let flight = &mut self.air.all[n];
        flight.pictures.push(picture);
        self.covered += u64::from(over.is_some());
        flight.pictures.extend(over.map(|(t, ..)| t));
        if self.apart.is_some() {
            flight.fg_copies = inputs.as_ref().map(|i| i.copies.clone());
        }
        self.air.fly(n, &self.queue)?;
        let made = self.air.n;
        self.sheets.iter_mut().filter(|s| s.until == u64::MAX).for_each(|s| s.until = made);
        if let Some((bytes, footprint)) = read {
            self.air.settle(&self.queue)?;
            match mapped(&bytes) {
                Ok(rows) => self.shots.take(frame, Shot { size, format: shows, pitch: footprint.RowPitch as usize, rows, white }),
                Err(why) => note(&mut self.whys, format!("a picture for a file: {why}")),
            }
        }
        if let Some(apart) = &mut self.apart {
            // (The rest is the thread's.)
            apart.waiting.push_back(Waiting { number: apart.frames, at: apart.frames as usize % between::FRAMES, pictures, made });
            apart.frames += 1;
            apart.follows = true;
            self.told.notify_all();
            super::lead::whole(number);
            reflex::presented(number);
            return Ok(());
        }
        let done = if xefg::presents() {
            xefg::before_present();
            let done = self.present();
            xefg::after_present(&self.queue, framegen::copies_of(inputs), bare);
            done
        } else {
            let buffers = self.chain.as_ref().map_or(BUFFERS, |c| c.buffers);
            framegen::present(number, inputs, bare, size, buffers);
            let done = self.present();
            streamline::presented();
            done
        };
        super::lead::whole(number);
        reflex::presented(number);
        done?;
        self.shown += 1;
        frames::shown();
        Ok(())
    }

    fn present(&mut self) -> Result<(), String> {
        let chain = self.chain.as_mut().ok_or("there is no window")?;
        chain.present()?;
        chain.ways.one(&chain.swap, chain.size);
        Ok(())
    }

    /// Draws a picture for the window into `view`, with what lies over it. `slot`: where its views go.
    ///
    /// # Safety
    /// As [`Pass::draw`].
    unsafe fn lay(
        &mut self,
        list: &ID3D12GraphicsCommandList7,
        slot: usize,
        view: D3D12_CPU_DESCRIPTOR_HANDLE,
        (size, format): ([u32; 2], DXGI_FORMAT),
        laid: &Laid,
        panes: &[Arc<Pane>],
    ) -> Result<(), String> {
        // SAFETY: the caller's.
        unsafe {
            self.pass.draw(&self.device, list, slot as u32, view, size, format, laid)?;
            for pane in panes {
                let sheet = Sheet::of(&mut self.sheets, &self.device, pane, laid.white, self.air.fence.GetCompletedValue());
                let laid = sheet.and_then(|at| self.pass.lay(&self.device, list, format, pane, at));
                // (The picture is shown without it, then.)
                if let Err(why) = laid {
                    note(&mut self.whys, format!("a panel: {why}"));
                }
            }
        }
        Ok(())
    }

    // Pictures between the engine's ([`between`]).

    /// From here on there are pictures between the engine's, or none any more. The window gets other buffers: those it has belong to the other queue.
    fn turn(&mut self, on: bool) -> Result<(), String> {
        let apart = match on.then(|| Apart::new(&self.device)).transpose() {
            Ok(apart) => apart,
            Err(why) => {
                note(&mut self.whys, why);
                self.refused = true;
                return Ok(());
            }
        };
        self.flush()?;
        self.settle()?;
        xefg::resizing(&self.queue);
        self.chain = None;
        xefg::shutdown(&self.queue);
        self.apart = apart;
        tracing::info!("PC renderer: {} pictures are shown between the engine's", if on { "from here on" } else { "no" });
        Ok(())
    }

    /// Until the card is through with all of the present's.
    fn settle(&mut self) -> Result<(), String> {
        self.air.settle(&self.queue)?;
        self.apart.as_mut().map_or(Ok(()), |a| a.air.settle(&a.queue))
    }

    /// There are textures of these sizes for what waits. Whether they are those of the frame before.
    fn keep(&mut self, sizes: Sizes) -> Result<bool, String> {
        if self.apart.as_ref().and_then(|a| a.kept.as_ref()).is_some_and(|k| k.of == sizes) {
            return Ok(true);
        }
        self.flush()?;
        self.settle()?;
        if let Some(apart) = &mut self.apart {
            // (Not both at once.)
            apart.kept = None;
            apart.kept = Some(Kept::new(&self.device, sizes)?);
        }
        Ok(false)
    }

    /// Has the frame's pictures made, and draws each as the window is to show it, in the place whose turn it is. How many it has then, and what is read
    /// back of the engine's own if `shot`.
    ///
    /// # Safety
    /// As [`Pass::draw`]; `n` is the list's place.
    unsafe fn finish(
        &mut self,
        list: &ID3D12GraphicsCommandList7,
        n: usize,
        newest: &Newest,
        laid: &Laid,
        panes: &[Arc<Pane>],
        shot: bool,
    ) -> Result<(Option<(ID3D12Resource, D3D12_SUBRESOURCE_FOOTPRINT)>, usize), String> {
        let apart = self.apart.as_mut().ok_or("nothing waits to be shown")?;
        let kept = apart.kept.as_ref().ok_or("nothing waits to be shown")?;
        let at = apart.frames as usize % between::FRAMES;
        // (Its last picture was shown, or there would be no room; the card may still be at it.)
        apart.air.wait(apart.until[at])?;
        // SAFETY: the caller's; what waits and what makes it stay as long as the card needs them ([`Self::settle`] before they go).
        unsafe {
            let made = self.between.make(list, newest, &kept.into).unwrap_or_else(|why| {
                note(&mut self.whys, format!("pictures between the engine's: {why}"));
                false
            });
            let into = if made { kept.into.clone() } else { Vec::new() };
            let (sizes, to) = (kept.of, kept.frames[at].clone());
            for k in 0..=into.len() {
                let (target, view) = &to[k];
                barrier(list, target, Use::Home, Use::Target);
                let laid = match into.get(k) {
                    Some(texture) => {
                        barrier(list, texture, Use::Home, Use::Home);
                        &Laid { under: Part { texture, ..laid.under }, ..*laid }
                    }
                    None => laid,
                };
                self.lay(list, n + k * IN_THE_AIR, *view, (sizes.window, sizes.window_format), laid, panes)?;
                barrier(list, target, Use::Target, Use::Home);
            }
            let read = if shot { for_a_file(&self.device, list, &to[into.len()].0, &mut self.whys) } else { None };
            Ok((read, into.len() + 1))
        }
    }

    /// The frame that is shown now, or next.
    fn first(&self) -> Option<&Waiting> {
        self.apart.as_ref()?.waiting.front()
    }

    /// The card has made the frame after that one too: there is no time to show what was made between them.
    fn behind(&self) -> bool {
        let next = self.apart.as_ref().and_then(|a| a.waiting.get(1));
        // SAFETY: a plain query.
        next.is_some_and(|w| w.made <= unsafe { self.air.fence.GetCompletedValue() })
    }

    /// Shows a picture of the first frame that waits, which the card has made. With the last one the frame is over, whether that is shown or not.
    fn show_waiting(&mut self, k: usize) -> Result<(), String> {
        let (Some(apart), Some(chain)) = (&mut self.apart, &self.chain) else { return Ok(()) };
        let Some(&Waiting { number, at, pictures, .. }) = apart.waiting.front() else { return Ok(()) };
        let last = k + 1 == pictures;
        tracing::trace!("frame {number}: picture {k} of {pictures}");
        #[cfg(test)]
        self.order.push((number, k, Instant::now()));
        if last {
            apart.waiting.pop_front();
            self.told.notify_all();
        }
        if self.lost {
            return Ok(());
        }
        if !window::lives(chain.window) {
            self.lost = true;
            self.told.notify_all();
            system::end("its window is gone");
            return Ok(());
        }
        let picture = &apart.kept.as_ref().ok_or("nothing waits to be shown")?.frames[at][k].0;
        let n = apart.air.open(&self.device)?;
        let list = apart.air.all[n].list.clone();
        // SAFETY: an open list of ours; the picture is made and nobody writes it before `until`. The buffers live until the queue is done.
        unsafe {
            let (buffer, _) = chain.targets.get(chain.swap.GetCurrentBackBufferIndex() as usize).ok_or("the window has no buffers")?;
            barrier(&list, buffer, Use::Shown, Use::CopiedInto);
            list.CopyResource(buffer, picture);
            barrier(&list, buffer, Use::CopiedInto, Use::Shown);
        }
        apart.air.fly(n, &apart.queue)?;
        apart.until[at] = apart.air.n;
        self.present()?;
        if let Some(apart) = &mut self.apart {
            apart.distances.one(Instant::now());
            apart.shown += u64::from(!last);
        }
        if last {
            self.shown += 1;
            frames::shown();
        }
        Ok(())
    }

    /// Shows what still waits, of each frame the engine's own picture.
    fn flush(&mut self) -> Result<(), String> {
        while let Some(&Waiting { pictures, made, .. }) = self.first() {
            self.air.wait(made)?;
            self.show_waiting(pictures - 1)?;
        }
        Ok(())
    }
}

impl Drop for State {
    fn drop(&mut self) {
        // (Nothing goes while the card has it. Of a device that is gone nobody has anything.)
        let _ = self.settle();
        xefg::resizing(&self.queue);
        self.chain = None;
        xefg::shutdown(&self.queue);
    }
}

/// What a buffer of the window's is used for.
#[derive(Clone, Copy)]
enum Use {
    Shown,
    Target,
    CopiedFrom,
    CopiedInto,
    /// As the renderer's textures between two things done with them (`layouts.rs`).
    Home,
}

impl Use {
    fn api(self) -> (D3D12_BARRIER_SYNC, D3D12_BARRIER_ACCESS, D3D12_BARRIER_LAYOUT) {
        match self {
            Use::Shown => (D3D12_BARRIER_SYNC_NONE, D3D12_BARRIER_ACCESS_NO_ACCESS, D3D12_BARRIER_LAYOUT_PRESENT),
            Use::Target => (D3D12_BARRIER_SYNC_RENDER_TARGET, D3D12_BARRIER_ACCESS_RENDER_TARGET, D3D12_BARRIER_LAYOUT_RENDER_TARGET),
            Use::CopiedFrom => (D3D12_BARRIER_SYNC_COPY, D3D12_BARRIER_ACCESS_COPY_SOURCE, D3D12_BARRIER_LAYOUT_COPY_SOURCE),
            Use::CopiedInto => (D3D12_BARRIER_SYNC_COPY, D3D12_BARRIER_ACCESS_COPY_DEST, D3D12_BARRIER_LAYOUT_COPY_DEST),
            Use::Home => (D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_ACCESS_COMMON, D3D12_BARRIER_LAYOUT_COMMON),
        }
    }
}

/// # Safety
/// An open list; `buffer` lives until it has run.
unsafe fn barrier(list: &ID3D12GraphicsCommandList7, buffer: &ID3D12Resource, from: Use, to: Use) {
    let ((sync, access, layout), (next, wants, then)) = (from.api(), to.api());
    let one = [D3D12_TEXTURE_BARRIER {
        SyncBefore: sync,
        SyncAfter: next,
        AccessBefore: access,
        AccessAfter: wants,
        LayoutBefore: layout,
        LayoutAfter: then,
        // SAFETY: a borrowed pointer the barrier never releases.
        pResource: unsafe { std::mem::transmute_copy(buffer) },
        Subresources: D3D12_BARRIER_SUBRESOURCE_RANGE { IndexOrFirstMipLevel: u32::MAX, ..Default::default() },
        Flags: D3D12_TEXTURE_BARRIER_FLAG_NONE,
    }];
    let group = [D3D12_BARRIER_GROUP {
        Type: D3D12_BARRIER_TYPE_TEXTURE,
        NumBarriers: 1,
        Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: one.as_ptr() },
    }];
    // SAFETY: the caller's.
    unsafe { list.Barrier(&group) };
}

/// [`read_back`] for a picture that goes into a file. If it fails, the frame is shown without it.
///
/// # Safety
/// As [`read_back`].
unsafe fn for_a_file(
    device: &ID3D12Device,
    list: &ID3D12GraphicsCommandList7,
    from: &ID3D12Resource,
    whys: &mut BTreeMap<String, u64>,
) -> Option<(ID3D12Resource, D3D12_SUBRESOURCE_FOOTPRINT)> {
    // SAFETY: the caller's.
    unsafe { read_back(device, list, from) }.map_err(|why| note(whys, format!("a picture for a file: {why}"))).ok()
}

/// Records a copy of `buffer`, which is to be copied from, into memory of the processor's.
///
/// # Safety
/// As [`barrier`].
unsafe fn read_back(
    device: &ID3D12Device,
    list: &ID3D12GraphicsCommandList7,
    buffer: &ID3D12Resource,
) -> Result<(ID3D12Resource, D3D12_SUBRESOURCE_FOOTPRINT), String> {
    #[cfg(test)]
    if tests::NO_MEMORY.get() {
        return Err("no memory for a picture of the window".into());
    }
    let (mut at, mut bytes) = (D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(), 0);
    let mut to: Option<ID3D12Resource> = None;
    // SAFETY: questions about a live texture, a plain creation, and a copy of all of it into a buffer made for that.
    unsafe {
        device.GetCopyableFootprints(&buffer.GetDesc(), 0, 1, 0, Some(&mut at), None, None, Some(&mut bytes));
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: bytes,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
        device
            .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut to)
            .map_err(err("memory for a picture of the window"))?;
        let to = to.as_ref().ok_or("no memory for a picture of the window")?;
        let place = |r: &ID3D12Resource, kind, what| D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(r),
            Type: kind,
            Anonymous: what,
        };
        let from = place(buffer, D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX, D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 });
        let into = place(to, D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT, D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: at });
        list.CopyTextureRegion(&into, 0, 0, 0, &from, None);
    }
    Ok((to.ok_or("no memory for a picture of the window")?, at.Footprint))
}

/// What is in memory of the processor's that the card wrote.
fn mapped(from: &ID3D12Resource) -> Result<Vec<u8>, String> {
    let mut p = std::ptr::null_mut();
    // SAFETY: the card is through with it (the caller waited); read within its size.
    unsafe {
        from.Map(0, None, Some(&mut p)).map_err(err("a picture of the window"))?;
        let bytes = std::slice::from_raw_parts(p.cast::<u8>(), from.GetDesc().Width as usize).to_vec();
        from.Unmap(0, None);
        Ok(bytes)
    }
}

// ---------------------------------------------------------------------------
// The panels
// ---------------------------------------------------------------------------

/// Memory of the processor's that the card reads a panel from.
struct Sheet {
    buffer: ID3D12Resource,
    /// Where it lies for the processor, and how many texels fit.
    at: *mut u32,
    texels: usize,
    has: Arc<Pane>,
    /// How bright its white is, as [`Laid::white`].
    white: f32,
    /// The present that read it last ([`Air`]); [`u64::MAX`]: the one that is made now.
    until: u64,
}

// SAFETY: `at` is the buffer's own memory, which anybody may write who has the sheet.
unsafe impl Send for Sheet {}

impl Sheet {
    /// Words in front of the texels: where the panel begins, how large it is, its white (`shaders/screen.hlsl` says why they are here).
    const HEAD: usize = 8;

    /// Where the card finds `pane`; the card is through with every present up to `done`. A sheet has a panel for as long as that is shown; then
    /// another gets it.
    fn of(all: &mut Vec<Sheet>, device: &ID3D12Device, pane: &Arc<Pane>, white: f32, done: u64) -> Result<u64, String> {
        // (The card reads as many as the size says, whether they are there or not.)
        if pane.texels.len() != pane.size.iter().map(|&n| n as usize).product::<usize>() {
            return Err(format!("{} texels for {:?}", pane.texels.len(), pane.size));
        }
        let i = match all.iter().position(|s| Arc::ptr_eq(&s.has, pane) && s.white == white) {
            Some(i) => i,
            None => {
                let texels = pane.texels.len();
                let free = all.iter().position(|s| s.until <= done && s.texels >= texels);
                let i = match free {
                    Some(i) => i,
                    None => {
                        // (One that is too small is of no use any more.)
                        all.retain(|s| s.until > done);
                        all.push(Sheet::new(device, texels, pane.clone(), white)?);
                        all.len() - 1
                    }
                };
                // SAFETY: there is room for as many; nobody reads it now.
                unsafe {
                    let ([x, y], [width, height]) = (pane.at, pane.size);
                    let head: [u32; Self::HEAD] = [x, y, width, height, white.to_bits(), 0, 0, 0];
                    std::ptr::copy_nonoverlapping(head.as_ptr(), all[i].at, head.len());
                    std::ptr::copy_nonoverlapping(pane.texels.as_ptr(), all[i].at.add(head.len()), texels);
                }
                (all[i].has, all[i].white) = (pane.clone(), white);
                i
            }
        };
        all[i].until = u64::MAX;
        // SAFETY: a plain question.
        Ok(unsafe { all[i].buffer.GetGPUVirtualAddress() })
    }

    fn new(device: &ID3D12Device, texels: usize, has: Arc<Pane>, white: f32) -> Result<Sheet, String> {
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: 4 * (Self::HEAD + texels) as u64,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() };
        let (mut buffer, mut at): (Option<ID3D12Resource>, _) = (None, std::ptr::null_mut());
        // SAFETY: a plain creation; it stays mapped as long as it lives.
        unsafe {
            device
                .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_GENERIC_READ, None, &mut buffer)
                .map_err(err("memory for a panel"))?;
            let buffer = buffer.ok_or("no memory for a panel")?;
            buffer.Map(0, Some(&D3D12_RANGE::default()), Some(&mut at)).map_err(err("memory for a panel"))?;
            Ok(Sheet { buffer, at: at.cast(), texels, has, white, until: 0 })
        }
    }
}

// ---------------------------------------------------------------------------
// The lists
// ---------------------------------------------------------------------------

/// One list, and what it needs until it has run.
struct Flight {
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList7,
    /// It is open: it was opened for a present that has not sent it yet, or never will.
    open: bool,
    until: u64,
    pictures: Vec<Arc<Tex>>,
    fg_copies: Option<Arc<framegen::Copies>>,
}

/// Until the card has come to `n`.
fn wait(fence: &ID3D12Fence, n: u64) -> Result<(), String> {
    // SAFETY: a fence of ours. (Without an event the call itself waits.)
    unsafe {
        if fence.GetCompletedValue() < n {
            fence.SetEventOnCompletion(n, Default::default()).map_err(err("a present"))?;
        }
    }
    Ok(())
}

/// The present's lists on a queue.
pub(super) struct Air {
    fence: ID3D12Fence,
    n: u64,
    all: Vec<Flight>,
}

impl Air {
    pub(super) fn new(device: &ID3D12Device) -> Result<Air, String> {
        // SAFETY: a plain creation.
        let fence = unsafe { device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.map_err(err("a fence for the present"))?;
        Ok(Air { fence, n: 0, all: Vec::new() })
    }

    fn wait(&self, n: u64) -> Result<(), String> {
        wait(&self.fence, n)
    }

    /// Until the card is through with all, the last present as well: it comes after its list, and has the window's buffer until it is done.
    fn settle(&mut self, queue: &ID3D12CommandQueue) -> Result<(), String> {
        self.n += 1;
        // SAFETY: a fence of ours.
        unsafe { queue.Signal(&self.fence, self.n) }.map_err(err("a present"))?;
        self.wait(self.n)
    }

    /// An open list: its place.
    fn open(&mut self, device: &ID3D12Device) -> Result<usize, String> {
        // SAFETY: a plain query.
        let done = unsafe { self.fence.GetCompletedValue() };
        let oldest = (0..self.all.len()).min_by_key(|&i| self.all[i].until);
        let i = match oldest {
            Some(i) if self.all[i].until <= done || self.all.len() >= IN_THE_AIR => i,
            _ => {
                // SAFETY: plain creations. (A new list is open; it is closed so that both kinds begin alike.)
                let (allocator, list) = unsafe {
                    let allocator: ID3D12CommandAllocator =
                        device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).map_err(err("memory for the present's list"))?;
                    let list: ID3D12GraphicsCommandList =
                        device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).map_err(err("the present's list"))?;
                    list.Close().map_err(err("the present's list"))?;
                    (allocator, list.cast::<ID3D12GraphicsCommandList7>().map_err(err("a list that knows barriers"))?)
                };
                self.all.push(Flight { allocator, list, open: false, until: 0, pictures: Vec::new(), fg_copies: None });
                self.all.len() - 1
            }
        };
        self.wait(self.all[i].until)?;
        let f = &mut self.all[i];
        f.pictures.clear();
        f.fg_copies = None;
        // SAFETY: the card is through with both.
        unsafe {
            // (A present that failed left it open, and one that is open does not begin anew. What is in it goes nowhere.)
            if std::mem::take(&mut f.open) {
                let _ = f.list.Close();
            }
            f.allocator.Reset().map_err(err("the present's list again"))?;
            f.list.Reset(&f.allocator, None).map_err(err("the present's list again"))?;
        }
        f.open = true;
        Ok(i)
    }

    /// The list at `i` goes to the card.
    fn fly(&mut self, i: usize, queue: &ID3D12CommandQueue) -> Result<(), String> {
        let f = &mut self.all[i];
        f.open = false;
        // SAFETY: a list of ours, closed here; what it uses is kept with it.
        unsafe {
            f.list.Close().map_err(err("the present's list closes"))?;
            let list = f.list.cast().map_err(err("the present's list"))?;
            // (Only now: nobody is to wait for a list the card never gets.)
            self.n += 1;
            f.until = self.n;
            queue.ExecuteCommandLists(&[Some(list)]);
            queue.Signal(&self.fence, self.n).map_err(err("a present"))
        }
    }
}

// ---------------------------------------------------------------------------
// The window's buffers
// ---------------------------------------------------------------------------

struct Chain {
    swap: IDXGISwapChain3,
    window: usize,
    buffers: u32,
    size: [u32; 2],
    /// The size of the engine's pictures.
    drawn: [u32; 2],
    format: DXGI_FORMAT,
    /// A present need not wait for the screen's refresh (one of variable refresh follows it).
    tears: bool,
    views: ID3D12DescriptorHeap,
    targets: Vec<(ID3D12Resource, D3D12_CPU_DESCRIPTOR_HANDLE)>,
    /// As [`Laid::white`].
    white: f32,
    ways: Ways,
}

impl Chain {
    /// `queue`: the one that presents, and whether it is the engine's. `drawn`: the size of the engine's pictures.
    fn new(
        device: &ID3D12Device,
        (queue, engines): (&ID3D12CommandQueue, bool),
        window: usize,
        size: [u32; 2],
        drawn: [u32; 2],
        format: DXGI_FORMAT,
    ) -> Result<Chain, String> {
        let hwnd = HWND(window as *mut _);
        // SAFETY: plain creations for a window of this process.
        let mut chain = unsafe {
            let factory: IDXGIFactory5 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).map_err(err("a window's buffers"))?;
            let mut can = BOOL(0);
            let asked = factory.CheckFeatureSupport(DXGI_FEATURE_PRESENT_ALLOW_TEARING, (&raw mut can).cast(), size_of::<BOOL>() as u32);
            let tears = asked.is_ok() && can.as_bool() && !on("LARP_NO_TEARING");
            let count = swap_buffers(engines && xefg::on());
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: size[0],
                Height: size[1],
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: count,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                Flags: flags(tears).0 as u32,
                ..Default::default()
            };
            // (Frame generation shows the frames: the buffers are its proxy then.)
            let through: Option<IDXGISwapChain3> = if engines && xefg::on() {
                factory.cast::<IDXGIFactory2>().ok().and_then(|f| xefg::swap_chain(&f, device, queue, hwnd, &desc))
            } else {
                factory.cast::<IDXGIFactory2>().ok().filter(|_| engines).and_then(|f| streamline::swap_chain_factory(&f)).and_then(|(proxy, on)| {
                    let made = proxy.CreateSwapChainForHwnd(&on, hwnd, &desc, None, None);
                    streamline::swap_chain_made(made.is_ok(), made.as_ref().err());
                    made.ok().and_then(|s| s.cast::<IDXGISwapChain3>().ok())
                })
            };
            let swap = match through {
                Some(swap) => swap,
                None => factory
                    .CreateSwapChainForHwnd(queue, hwnd, &desc, None, None)
                    .map_err(err("a window's buffers"))?
                    .cast::<IDXGISwapChain3>()
                    .map_err(err("a window's buffers"))?,
            };
            // (Alt+Enter is the window's own affair: what DXGI makes of it shows nothing of a chain like this.)
            if let Err(e) = factory.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER) {
                tracing::warn!("PC renderer: DXGI still handles Alt+Enter: {e}");
            }
            let desc = D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV, NumDescriptors: count, ..Default::default() };
            let views = device.CreateDescriptorHeap(&desc).map_err(err("views of a window's buffers"))?;
            Chain { swap, window, buffers: count, size, drawn, format, tears, views, targets: Vec::new(), white: 0.0, ways: Ways::default() }
        };
        chain.take(device)?;
        chain.tell();
        tracing::info!("PC renderer: the window shows {}{}", chain.shows(), if chain.past_refresh() { ", not held by the screen's refresh" } else { "" });
        Ok(chain)
    }

    /// For the log: its buffers, and the engine's pictures in them.
    fn shows(&self) -> String {
        let ([width, height], [w, h]) = (self.size, self.drawn);
        let of = format!("{width}x{height} of format {}", self.format.0);
        if self.size == self.drawn {
            return of;
        }
        let Place { at, size } = output::place(self.drawn, self.size);
        format!("{of}, in it pictures of {w}x{h} as {}x{} at {},{}", size[0], size[1], at[0], at[1])
    }

    /// The window hears how large its picture is, and the mouse where in the window it is to be seen.
    fn tell(&self) {
        window::shows(self.drawn);
        hustler_input::picture_lies(output::place(self.drawn, self.size).parts(self.size));
    }

    /// The engine's pictures have this size now.
    fn of(&mut self, drawn: [u32; 2]) {
        if self.drawn != drawn {
            self.drawn = drawn;
            self.tell();
            tracing::info!("PC renderer: the window shows {} now", self.shows());
        }
    }

    /// The buffers as they are now.
    fn take(&mut self, device: &ID3D12Device) -> Result<(), String> {
        // SAFETY: views of live buffers in a heap that has room for them.
        unsafe {
            let first = self.views.GetCPUDescriptorHandleForHeapStart().ptr;
            let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV) as usize;
            for i in 0..self.buffers {
                let buffer: ID3D12Resource = self.swap.GetBuffer(i).map_err(err("a window's buffer"))?;
                let view = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: first + step * i as usize };
                let desc = D3D12_RENDER_TARGET_VIEW_DESC { Format: self.format, ViewDimension: D3D12_RTV_DIMENSION_TEXTURE2D, ..Default::default() };
                device.CreateRenderTargetView(&buffer, Some(&desc), view);
                self.targets.push((buffer, view));
            }
        }
        self.white = 0.0;
        if self.format == super::bright::FORMAT && super::bright::white() > 0.0 {
            match super::bright::tell(&self.swap) {
                Ok(()) => self.white = super::bright::white(),
                Err(why) => tracing::warn!("HDR: {why}; falling back to SDR"),
            }
        }
        Ok(())
    }

    /// The engine's pictures have another size or format, or the buffers are to have another size. (The card is through with every present.)
    fn change(&mut self, device: &ID3D12Device, size: [u32; 2], drawn: [u32; 2], format: DXGI_FORMAT) -> Result<(), String> {
        streamline::resizing();
        self.targets.clear();
        // (It has no size before it has all its buffers: if one cannot be had, the next present asks again.)
        self.size = [0; 2];
        // SAFETY: nobody has a buffer any more.
        unsafe { self.swap.ResizeBuffers(self.buffers, size[0], size[1], format, flags(self.tears)) }.map_err(err("a window's buffers in another size"))?;
        self.format = format;
        self.take(device)?;
        (self.size, self.drawn) = (size, drawn);
        self.tell();
        tracing::info!("PC renderer: the window shows {} now", self.shows());
        Ok(())
    }

    /// Whether a present goes past the screen's refresh. Buffers larger than the screen the window is on now are left to the desktop, which makes them
    /// smaller.
    fn past_refresh(&self) -> bool {
        self.tears && !window::larger_than_screen(self.size)
    }

    fn present(&self) -> Result<(), String> {
        let (interval, how) = presented(super::frames::refreshes(), self.past_refresh());
        // SAFETY: the window's own buffers, which nothing draws into now but what was sent.
        unsafe { self.swap.Present(interval, how) }.ok().map_err(err("a present"))
    }
}

fn on(name: &str) -> bool {
    std::env::var(name).is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true"))
}

/// How a picture that waits for so many refreshes is presented; `past`: one that waits for none may go past the refresh. (Windows refuses a present
/// that does both.)
fn presented(refreshes: u32, past: bool) -> (u32, DXGI_PRESENT) {
    (refreshes, if refreshes == 0 && past { DXGI_PRESENT_ALLOW_TEARING } else { DXGI_PRESENT(0) })
}

fn flags(tears: bool) -> DXGI_SWAP_CHAIN_FLAG {
    if tears { DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING } else { DXGI_SWAP_CHAIN_FLAG(0) }
}

// ---------------------------------------------------------------------------
// The draw
// ---------------------------------------------------------------------------

/// A picture of the engine's, or one between two of them.
#[derive(Clone, Copy)]
struct Part<'a> {
    texture: &'a ID3D12Resource,
    format: DXGI_FORMAT,
    /// It is made for a screen in HDR.
    bright: bool,
}

/// What the window is to show.
#[derive(Clone, Copy)]
struct Laid<'a> {
    under: Part<'a>,
    over: Option<Part<'a>>,
    /// On a screen in HDR: how bright white is that nobody made for it (nits). 0: the screen is none.
    white: f32,
    /// Where in the window's buffer both are to be seen. Beside it is black.
    place: Place,
    /// The first of them is not as large as the buffer.
    scaled: bool,
}

/// What a pipeline of the present's draws.
#[derive(Clone, Copy, PartialEq)]
enum Draws {
    /// The pictures, the first of them texel for texel.
    Pictures,
    /// The pictures, larger or smaller than they are.
    Scaled,
    Pane,
}

struct Pass {
    signature: ID3D12RootSignature,
    /// Two views for each picture a list may draw.
    views: ID3D12DescriptorHeap,
    /// The pipelines for each format of a window.
    made: Vec<((DXGI_FORMAT, Draws), ID3D12PipelineState)>,
}

impl Pass {
    fn new(device: &ID3D12Device) -> Result<Pass, String> {
        let parameters = [
            D3D12_ROOT_PARAMETER1 {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                Anonymous: D3D12_ROOT_PARAMETER1_0 { Constants: D3D12_ROOT_CONSTANTS { Num32BitValues: 16, ..Default::default() } },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
            },
            // A panel's texels.
            D3D12_ROOT_PARAMETER1 {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_SRV,
                Anonymous: D3D12_ROOT_PARAMETER1_0 { Descriptor: D3D12_ROOT_DESCRIPTOR1::default() },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
            },
        ];
        let stretch = [D3D12_STATIC_SAMPLER_DESC {
            Filter: D3D12_FILTER_MIN_MAG_MIP_LINEAR,
            AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            MaxLOD: D3D12_FLOAT32_MAX,
            ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
            ..Default::default()
        }];
        let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
            Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
            Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
                Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                    NumParameters: parameters.len() as u32,
                    pParameters: parameters.as_ptr(),
                    NumStaticSamplers: 1,
                    pStaticSamplers: stretch.as_ptr(),
                    Flags: D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED,
                },
            },
        };
        // SAFETY: descriptions that live for the calls.
        unsafe {
            let mut blob = None;
            D3D12SerializeVersionedRootSignature(&desc, &mut blob, None).map_err(err("the present's root signature"))?;
            let blob = blob.ok_or("no root signature for the present")?;
            let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
            let heap = D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: 2 * SLOTS,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                ..Default::default()
            };
            Ok(Pass {
                signature: device.CreateRootSignature(0, bytes).map_err(err("the present's root signature"))?,
                views: device.CreateDescriptorHeap(&heap).map_err(err("views for the present"))?,
                made: Vec::new(),
            })
        }
    }

    fn pipeline(&mut self, device: &ID3D12Device, format: DXGI_FORMAT, draws: Draws) -> Result<ID3D12PipelineState, String> {
        if let Some((_, p)) = self.made.iter().find(|(of, _)| *of == (format, draws)) {
            return Ok(p.clone());
        }
        let code = |c: &[u8]| D3D12_SHADER_BYTECODE { pShaderBytecode: c.as_ptr().cast(), BytecodeLength: c.len() };
        let mut desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
            pRootSignature: ManuallyDrop::new(Some(self.signature.clone())),
            VS: code(CORNER),
            PS: code(match draws {
                Draws::Pictures => TEXEL,
                Draws::Scaled => SCALED,
                Draws::Pane => PANE,
            }),
            SampleMask: u32::MAX,
            RasterizerState: D3D12_RASTERIZER_DESC { FillMode: D3D12_FILL_MODE_SOLID, CullMode: D3D12_CULL_MODE_NONE, ..Default::default() },
            PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
            NumRenderTargets: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        };
        desc.RTVFormats[0] = format;
        let blend = &mut desc.BlendState.RenderTarget[0];
        blend.RenderTargetWriteMask = D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8;
        if draws == Draws::Pane {
            // (Its colours are multiplied by how much it covers.)
            blend.BlendEnable = true.into();
            (blend.SrcBlend, blend.DestBlend, blend.BlendOp) = (D3D12_BLEND_ONE, D3D12_BLEND_INV_SRC_ALPHA, D3D12_BLEND_OP_ADD);
            (blend.SrcBlendAlpha, blend.DestBlendAlpha, blend.BlendOpAlpha) = (D3D12_BLEND_ZERO, D3D12_BLEND_ONE, D3D12_BLEND_OP_ADD);
        }
        // SAFETY: a description that lives for the call, with programs of ours.
        let made = unsafe { device.CreateGraphicsPipelineState::<ID3D12PipelineState>(&desc) };
        // SAFETY: the reference it took above, once.
        unsafe { ManuallyDrop::drop(&mut desc.pRootSignature) };
        let made = made.map_err(err("the present's pipeline"))?;
        self.made.push(((format, draws), made.clone()));
        Ok(made)
    }

    /// Lays a panel over what [`Self::draw`] has drawn; it is at `sheet` for the card.
    ///
    /// # Safety
    /// The list [`Self::draw`] was called with last, still open; the sheet lives until it has run.
    unsafe fn lay(
        &mut self,
        device: &ID3D12Device,
        list: &ID3D12GraphicsCommandList7,
        format: DXGI_FORMAT,
        pane: &Pane,
        sheet: u64,
    ) -> Result<(), String> {
        let pipeline = self.pipeline(device, format, Draws::Pane)?;
        let ([x, y], [width, height]) = (pane.at, pane.size);
        let room = RECT { left: x as i32, top: y as i32, right: (x + width) as i32, bottom: (y + height) as i32 };
        // SAFETY: the caller's.
        unsafe {
            list.SetPipelineState(&pipeline);
            list.SetGraphicsRootShaderResourceView(1, sheet);
            // (The picture's need not reach there: beside it is black.)
            let [left, top, w, h] = [x, y, width, height].map(|n| n as f32);
            list.RSSetViewports(&[D3D12_VIEWPORT { TopLeftX: left, TopLeftY: top, Width: w, Height: h, MaxDepth: 1.0, ..Default::default() }]);
            list.RSSetScissorRects(&[room]);
            list.DrawInstanced(3, 1, 0, 0);
        }
        Ok(())
    }

    /// Draws it into `target`, a buffer of `size` and `format`. `n`: the list's place, and as many times [`IN_THE_AIR`] as it has drawn pictures before.
    ///
    /// # Safety
    /// An open list; the pictures lie as the renderer leaves them (`layouts.rs`), and live until it has run.
    #[allow(clippy::too_many_arguments)]
    unsafe fn draw(
        &mut self,
        device: &ID3D12Device,
        list: &ID3D12GraphicsCommandList7,
        n: u32,
        target: D3D12_CPU_DESCRIPTOR_HANDLE,
        size: [u32; 2],
        format: DXGI_FORMAT,
        laid: &Laid,
    ) -> Result<(), String> {
        // SAFETY: forwarded from caller.
        unsafe { self.draw_with_grade(device, list, n, target, size, format, laid, grade::snapshot()) }
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn draw_with_grade(
        &mut self,
        device: &ID3D12Device,
        list: &ID3D12GraphicsCommandList7,
        n: u32,
        target: D3D12_CPU_DESCRIPTOR_HANDLE,
        size: [u32; 2],
        format: DXGI_FORMAT,
        laid: &Laid,
        g: grade::Params,
    ) -> Result<(), String> {
        const COVERED: u32 = 1;
        const UNDER_IS_PLAIN: u32 = 2;
        const OVER_IS_PLAIN: u32 = 4;
        const GRADE_ACTIVE: u32 = 8;
        let pipeline = self.pipeline(device, format, if laid.scaled { Draws::Scaled } else { Draws::Pictures })?;
        let slot = 2 * (n % SLOTS);
        // SAFETY: the caller's; the slots are this picture's alone.
        unsafe {
            let first = self.views.GetCPUDescriptorHandleForHeapStart().ptr;
            let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
            for (i, part) in [Some(&laid.under), laid.over.as_ref()].into_iter().enumerate() {
                let Some(part) = part else { continue };
                let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                    Format: part.format,
                    ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                    Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                    Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() } },
                };
                let at = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: first + step * (slot as usize + i) };
                device.CreateShaderResourceView(part.texture, Some(&desc), at);
            }
            let bright = laid.white > 0.0;
            let mut what = if bright && !laid.under.bright { UNDER_IS_PLAIN } else { 0 };
            if let Some(over) = &laid.over {
                what |= COVERED | if bright && !over.bright { OVER_IS_PLAIN } else { 0 };
            }
            let Place { at: [left, top], size: [width, height] } = laid.place;
            let [x, y, w, h] = [left, top, width, height].map(|n| n as f32);
            if g.active {
                what |= GRADE_ACTIVE;
            }
            let constants = [
                slot,
                slot + 1,
                what,
                laid.white.to_bits(),
                w.to_bits(),
                h.to_bits(),
                x.to_bits(),
                y.to_bits(),
                g.preset,
                g.strength.to_bits(),
                g.black_level.to_bits(),
                g.vibrance.to_bits(),
                g.contrast.to_bits(),
                g.sharpen.to_bits(),
                g.exposure_mul.to_bits(),
                0u32,
            ];
            list.SetDescriptorHeaps(&[Some(self.views.clone())]);
            list.SetGraphicsRootSignature(&self.signature);
            list.SetPipelineState(&pipeline);
            list.SetGraphicsRoot32BitConstants(0, constants.len() as u32, constants.as_ptr().cast(), 0);
            list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            if laid.place.size != size {
                list.ClearRenderTargetView(target, &[0.0, 0.0, 0.0, 1.0], None);
            }
            list.RSSetViewports(&[D3D12_VIEWPORT { TopLeftX: x, TopLeftY: y, Width: w, Height: h, MaxDepth: 1.0, ..Default::default() }]);
            list.RSSetScissorRects(&[RECT { left: left as i32, top: top as i32, right: (left + width) as i32, bottom: (top + height) as i32 }]);
            list.OMSetRenderTargets(1, Some(&target), false, None);
            list.DrawInstanced(3, 1, 0, 0);
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Pictures of the window for the test scenes
// ---------------------------------------------------------------------------

/// For whoever asked for one ([`pictures`]).
pub(super) struct Asked;

impl Shots for Asked {
    fn wants(&self, frame: u64) -> bool {
        pictures::wanted(frame)
    }

    fn take(&self, frame: u64, shot: Shot) {
        let [width, height] = shot.size.map(|n| n as usize);
        let order = if shot.format == DXGI_FORMAT_B8G8R8A8_UNORM { [2, 1, 0] } else { [0, 1, 2] };
        let texels = plain(&shot).map(|rows| {
            let rows = rows.chunks(shot.pitch).take(height).flat_map(|row| row[..4 * width].chunks_exact(4));
            rows.flat_map(|t| order.map(|c| t[c])).collect()
        });
        let why = || format!("a picture of format {} is not written down", shot.format.0);
        pictures::give(frame, texels.map(|texels| (shot.size, texels)).ok_or_else(why));
    }
}

/// The picture with eight bits a colour, as an ordinary screen would show it.
fn plain(shot: &Shot) -> Option<Vec<u8>> {
    match shot.format {
        DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_B8G8R8A8_UNORM => Some(shot.rows.clone()),
        DXGI_FORMAT_R10G10B10A2_UNORM => {
            let word = |w: &[u8]| {
                let w = u32::from_le_bytes([w[0], w[1], w[2], w[3]]);
                let c = [w & 1023, w >> 10 & 1023, w >> 20 & 1023].map(|c| f64::from(c) / 1023.0);
                let [r, g, b] = if shot.white > 0.0 { dimmed(c, f64::from(shot.white)) } else { c }.map(|c| (c * 255.0).round() as u8);
                [r, g, b, 255]
            };
            Some(shot.rows.chunks_exact(4).flat_map(word).collect())
        }
        _ => None,
    }
}

/// A colour for a screen in HDR as an ordinary one shows it, where white is `white` nits: brighter ones are white.
fn dimmed(c: [f64; 3], white: f64) -> [f64; 3] {
    let nits = c.map(|c| {
        let p = c.powf(1.0 / 78.84375);
        10000.0 * ((p - 0.8359375).max(0.0) / (18.8515625 - 18.6875 * p)).powf(1.0 / 0.1593017578125)
    });
    // BT.2020 to BT.709.
    const NARROW: [[f64; 3]; 3] = [[1.6604910, -0.5876411, -0.0728499], [-0.1245505, 1.1328999, -0.0083494], [-0.0181508, -0.1005789, 1.1187297]];
    NARROW.map(|row| (row.iter().zip(nits).map(|(m, n)| m * n).sum::<f64>() / white).clamp(0.0, 1.0).powf(1.0 / 2.2))
}

#[cfg(test)]
#[path = "screen_tests.rs"]
mod tests;
