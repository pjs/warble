// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Opens real files in a real, locked-down helper. The helper is this same program, started again, which is why it
//! brings its own `main`.

use std::io::{Cursor, Write};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use image::{Delay, DynamicImage, Frame, ImageFormat, Rgba, RgbaImage};
use warble_media::{Clip, Fail, HELPER, MOST_PIXELS, Opener, Speaker, What, helper, lock};

const CLIP: &[u8] = include_bytes!("files/clip.mp4");
const OPUS: &[u8] = include_bytes!("files/tone.ogg");
const MP3: &[u8] = include_bytes!("files/tone.mp3");

fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some(HELPER) => std::process::exit(helper()),
        Some("--try") => std::process::exit(break_out(&args[1..])),
        _ => {}
    }
    let tests: [(&str, fn()); 14] = [
        ("pictures_are_opened_and_fit", pictures_are_opened_and_fit),
        ("a_moving_picture_gives_its_frames", a_moving_picture_gives_its_frames),
        ("a_huge_picture_waits_to_be_asked_for", a_huge_picture_waits_to_be_asked_for),
        ("a_tiny_file_takes_no_long_time", a_tiny_file_takes_no_long_time),
        ("a_picture_is_cut_to_a_square", a_picture_is_cut_to_a_square),
        ("a_picture_gets_light_enough_for_a_message", a_picture_gets_light_enough_for_a_message),
        ("files_say_what_they_are", files_say_what_they_are),
        ("rubbish_opens_nothing", rubbish_opens_nothing),
        ("a_clip_plays", a_clip_plays),
        ("what_was_cut_off_does_not_play", what_was_cut_off_does_not_play),
        ("sound_that_begins_late_is_late", sound_that_begins_late_is_late),
        ("a_clip_shows_the_right_way_up", a_clip_shows_the_right_way_up),
        ("sound_that_cannot_be_played_is_told", sound_that_cannot_be_played_is_told),
        ("nothing_gets_out", nothing_gets_out),
    ];
    let only = args.iter().find(|a| !a.starts_with('-'));
    for (name, test) in tests {
        if only.is_none_or(|o| name.contains(o.as_str())) {
            test();
            println!("test {name} ... ok");
        }
    }
}

/// What someone who took over the helper would try. Says so if it works.
fn break_out(how: &[String]) -> i32 {
    if lock::down().is_err() {
        return 2;
    }
    let out = match how[0].as_str() {
        "nothing" => true,
        "read" => std::fs::read(&how[1]).is_ok(),
        "write" => std::fs::write(&how[1], "x").is_ok(),
        "list" => std::fs::read_dir(&how[1]).is_ok(),
        "call" => std::net::TcpStream::connect(&how[1]).is_ok(),
        "start" => std::process::Command::new(&how[1]).spawn().is_ok(),
        _ => false,
    };
    if out {
        // The way the helper says that it's done.
        let _ = std::io::stdout().write_all(&[1, 0, 0, 0, 7]);
    }
    1
}

fn opener() -> Opener {
    Opener::new(std::env::current_exe().unwrap(), vec![HELPER.into()])
}

fn picture(w: u32, h: u32, f: ImageFormat) -> Vec<u8> {
    let i = RgbaImage::from_fn(w, h, |x, _| if x < w / 2 { Rgba([255, 0, 0, 255]) } else { Rgba([0, 0, 255, 255]) });
    let mut b = Cursor::new(vec![]);
    let i = DynamicImage::ImageRgba8(i);
    if f == ImageFormat::Jpeg { i.into_rgb8().write_to(&mut b, f) } else { i.write_to(&mut b, f) }.unwrap();
    b.into_inner()
}

fn pictures_are_opened_and_fit() {
    let o = opener();
    for f in [ImageFormat::Png, ImageFormat::Jpeg, ImageFormat::WebP, ImageFormat::Gif] {
        let i = o.look(&picture(400, 200, f), (100, 100), false).unwrap();
        assert_eq!((i.len(), i[0].width, i[0].height, i[0].ms), (1, 100, 50, 0), "{f:?}");
        let (l, r) = (&i[0].rgba[25 * 400 + 40..][..4], &i[0].rgba[25 * 400 + 320..][..4]);
        assert!(l[0] > 240 && l[2] < 15 && r[0] < 15 && r[2] > 240, "{f:?}: {l:?} {r:?}");
        // One that is small enough stays as it is.
        let i = o.look(&picture(40, 20, f), (100, 100), false).unwrap();
        assert_eq!((i[0].width, i[0].height), (40, 20));
    }
}

fn a_moving_picture_gives_its_frames() {
    let mut b = vec![];
    {
        let mut e = image::codecs::gif::GifEncoder::new(&mut b);
        for (c, ms) in [(10, 200), (120, 50), (250, 0)] {
            let i = RgbaImage::from_pixel(30, 20, Rgba([c, c, c, 255]));
            e.encode_frame(Frame::from_parts(i, 0, 0, Delay::from_numer_denom_ms(ms, 1))).unwrap();
        }
    }
    let i = opener().look(&b, (300, 300), false).unwrap();
    assert_eq!(i.iter().map(|i| i.ms).collect::<Vec<_>>(), [200, 50, 100]);
    assert!(i[0].rgba[0] < 30 && i[2].rgba[0] > 230);
}

fn a_huge_picture_waits_to_be_asked_for() {
    let o = opener();
    let side = (MOST_PIXELS as f64).sqrt() as u32 + 10;
    let b = image::GrayImage::new(side, side);
    let mut png = Cursor::new(vec![]);
    b.write_to(&mut png, ImageFormat::Png).unwrap();
    let png = png.into_inner();
    assert_eq!(o.look(&png, (64, 64), false), Err(Fail::Huge));
    let i = o.look(&png, (64, 64), true).unwrap();
    assert_eq!((i[0].width, i[0].height), (64, 64));
    // A small file that says each of its frames is huge.
    let mut gif = vec![];
    let i = RgbaImage::from_pixel(30, 20, Rgba([9, 9, 9, 255]));
    image::codecs::gif::GifEncoder::new(&mut gif).encode_frames([Frame::new(i.clone()), Frame::new(i)]).unwrap();
    gif[6..10].copy_from_slice(&[0x60, 0xea, 0x60, 0xea]);
    assert_eq!(o.ask(&gif), Ok(What::Picture { width: 60_000, height: 60_000, frames: 1 }));
    assert!(matches!(o.look(&gif, (64, 64), true), Err(Fail::Huge)));
}

/// A moving picture that says how large it is and how large each of its frames is. They have one pixel in them.
fn empty_gif(all: (u16, u16), each: (u16, u16), n: usize) -> Vec<u8> {
    let size = |(w, h): (u16, u16)| [w.to_le_bytes(), h.to_le_bytes()].concat();
    let mut b = [&b"GIF89a"[..], &size(all), &[0x80, 0, 0], &[0; 6]].concat();
    for _ in 0..n {
        b.extend([0x21, 0xf9, 4, 4, 5, 0, 0, 0, 0x2c, 0, 0, 0, 0]);
        b.extend([&size(each)[..], &[0, 2, 2, 0x44, 1, 0]].concat());
    }
    b.push(0x3b);
    b
}

fn a_tiny_file_takes_no_long_time() {
    let o = opener();
    // It goes on for as long as it can without anyone having to wait.
    let small = o.look(&empty_gif((30, 20), (1, 1), 500), (100, 100), false).unwrap();
    assert_eq!(small.len(), 500);
    let large = o.look(&empty_gif((4000, 3000), (1, 1), 500), (100, 100), false).unwrap();
    assert!((10..100).contains(&large.len()), "{}", large.len());
    // Frames that are far larger than the picture, and one without any size.
    let began = Instant::now();
    for b in [empty_gif((10, 10), (60_000, 60_000), 50), empty_gif((44, 0), (10_000, 60_000), 50)] {
        assert_eq!(o.look(&b, (100, 100), false), Err(Fail::Broken));
        assert!(o.shrink(&b, 64).is_err());
        let _ = o.ask(&b);
    }
    assert!(began.elapsed() < Duration::from_secs(5), "{:?}", began.elapsed());
}

fn a_picture_is_cut_to_a_square() {
    let b = opener().shrink(&picture(900, 700, ImageFormat::Jpeg), 512).unwrap();
    let i = image::load_from_memory(&b).unwrap();
    assert_eq!((i.width(), i.height()), (512, 512));
}

fn a_picture_gets_light_enough_for_a_message() {
    let o = opener();
    // Noise is the hardest to make small.
    let mut seed = 1u32;
    let noise = image::RgbImage::from_fn(1280, 720, |_, _| {
        image::Rgb([0; 3].map(|_: u8| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 24) as u8
        }))
    });
    let mut b = std::io::Cursor::new(vec![]);
    noise.write_to(&mut b, ImageFormat::Png).unwrap();
    let b = b.into_inner();
    for most in [40_000, 4000] {
        let s = o.still(&b, 640, most).unwrap();
        assert!(s.len() <= most, "{}", s.len());
        let i = image::load_from_memory(&s).unwrap();
        assert!((1.6..1.95).contains(&(f64::from(i.width()) / f64::from(i.height()))), "{}x{}", i.width(), i.height());
    }
    let i = image::load_from_memory(&o.still(&picture(900, 700, ImageFormat::Jpeg), 640, 40_000).unwrap()).unwrap();
    assert_eq!(i.width(), 640);
}

fn files_say_what_they_are() {
    let o = opener();
    let is = |b: &[u8]| o.ask(&b.to_vec()).unwrap();
    assert_eq!(is(&picture(33, 21, ImageFormat::WebP)), What::Picture { width: 33, height: 21, frames: 1 });
    for (name, b) in [("opus", OPUS), ("mp3", MP3)] {
        let What::Sound { ms } = is(b) else { panic!("{name}: {:?}", is(b)) };
        assert!((950..1120).contains(&ms), "{name}: {ms}");
    }
    let What::Clip { width: 160, height: 90, ms, still } = is(CLIP) else { panic!("{:?}", is(CLIP)) };
    assert!((1950..2100).contains(&ms), "{ms}");
    let i = image::load_from_memory(&still).unwrap();
    assert_eq!((i.width(), i.height()), (160, 90));
}

fn rubbish_opens_nothing() {
    let o = opener();
    let mut seed = 7u32;
    let mut rubbish = vec![0u8; 50_000];
    for b in &mut rubbish {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        *b = (seed >> 24) as u8;
    }
    assert!(o.look(&rubbish, (50, 50), false).is_err());
    assert!(o.ask(&rubbish).is_err());
    assert!(o.ask(&Vec::new()).is_err());
    // A file that starts well and goes wrong later must not hurt either.
    for good in [CLIP, OPUS, MP3, &picture(300, 200, ImageFormat::Png)] {
        for at in [30, good.len() / 3, good.len() / 2] {
            let mut b = good.to_vec();
            b[at..].iter_mut().zip(&rubbish).for_each(|(b, r)| *b = *r);
            let _ = o.ask(&b);
            let _ = o.look(&b, (50, 50), false);
        }
    }
    // What a clip says about itself is at its end, and each number there can be wrong.
    for at in (CLIP.len() - 2714..CLIP.len()).step_by(29) {
        let mut b = CLIP.to_vec();
        b[at..].iter_mut().zip(&rubbish[at..at + 4]).for_each(|(b, r)| *b = *r);
        let _ = o.ask(&b);
    }
    // And the next one still opens.
    assert!(o.look(&picture(30, 20, ImageFormat::Png), (50, 50), false).is_ok());
}

/// Plays into nowhere, at the speed of a real one.
#[derive(Default)]
struct Pretend(Mutex<(usize, Option<Instant>)>);

struct Shared(Arc<Pretend>);

impl Speaker for Shared {
    fn push(&self, pcm: &[f32]) {
        let mut s = self.0.0.lock().unwrap();
        s.0 += pcm.len() / 2;
        s.1.get_or_insert_with(Instant::now);
    }
    fn left(&self) -> f64 {
        let all = self.0.0.lock().unwrap().0 as f64 / 48000.0;
        all - self.played()
    }
    fn played(&self) -> f64 {
        let s = self.0.0.lock().unwrap();
        s.1.map_or(0.0, |t| t.elapsed().as_secs_f64()).min(s.0 as f64 / 48000.0)
    }
    fn pause(&self, _: bool) {}
}

fn a_clip_plays() {
    let o = opener();
    for (from, frames) in [(0.0, 45..=50), (1.0, 20..=28)] {
        // A computer that is busy with something else shows fewer pictures, as it should. One of three times it isn't.
        let mut shown: Vec<(u64, u64)> = vec![];
        while !shown.last().is_some_and(|(n, late)| n <= frames.end() && n + late >= *frames.start()) {
            assert!(shown.len() < 3, "from {from} there were {shown:?} pictures, and those that came too late");
            shown.push(play(&o, CLIP.to_vec(), from, 2.0));
        }
    }
}

/// Plays a clip to its end, and gives back how many pictures there were, and how many this thread slept through.
fn play(o: &Opener, file: Vec<u8>, from: f64, end: f64) -> (u64, u64) {
    let ears = Arc::new(Pretend::default());
    let c = Clip::start(o, Arc::new(file), from, Box::new(Shared(ears.clone()))).unwrap();
    let begin = Instant::now();
    let (mut last, mut late) = (begin, 0);
    while !c.is_over() && begin.elapsed() < Duration::from_secs(6) {
        c.serial();
        // There are 25 of them a second.
        late += last.elapsed().as_millis() as u64 / 40;
        last = Instant::now();
        std::thread::sleep(Duration::from_millis(5));
    }
    let took = begin.elapsed().as_secs_f64();
    assert!((took - (end - from)).abs() < 0.5, "from {from} it took {took}");
    assert!((c.at() - end).abs() < 0.15, "it ended at {}", c.at());
    let p = c.picture().unwrap();
    assert_eq!((p.width, p.height), (160, 90));
    let heard = ears.0.lock().unwrap().0 as f64 / 48000.0;
    assert!((heard - (end - from)).abs() < 0.1, "from {from} there was {heard} s of sound");
    (c.serial(), late)
}

/// The clip with other lists of what plays, for its pictures and for its sound. Each entry has a length in thousandths
/// of a second, and where it begins in the units of the track, which are 12800 a second for the pictures and 48000 for
/// the sound. Nothing shows while it is -1.
fn with_lists(pictures: &[(u32, i32)], sound: &[(u32, i32)]) -> Vec<u8> {
    let four = |b: &[u8], at: usize| u32::from_be_bytes(b[at..at + 4].try_into().unwrap()) as usize;
    let mut b = CLIP.to_vec();
    let mut lists = [pictures, sound].into_iter();
    let movie = b.windows(4).rposition(|w| w == b"moov").unwrap() - 4;
    let mut at = movie + 8;
    while at < b.len() {
        let size = four(&b, at);
        if &b[at + 4..at + 8] == b"trak" {
            // The list comes right after the head of the track.
            let edit = at + 8 + four(&b, at + 8);
            let old = four(&b, edit);
            assert_eq!(&b[edit + 4..edit + 8], b"edts");
            let list = lists.next().unwrap();
            let all = list.len() as u32 * 12 + 16;
            let mut new = [&(all + 8).to_be_bytes()[..], b"edts", &all.to_be_bytes(), b"elst", &[0; 4]].concat();
            new.extend((list.len() as u32).to_be_bytes());
            for (len, from) in list {
                new.extend([len.to_be_bytes(), from.to_be_bytes(), [0, 1, 0, 0]].concat());
            }
            let more = new.len();
            b.splice(edit..edit + old, new);
            let size = size + more - old;
            b[at..at + 4].copy_from_slice(&(size as u32).to_be_bytes());
            at += size;
        } else {
            at += size;
        }
    }
    let size = (b.len() - movie) as u32;
    b[movie..movie + 4].copy_from_slice(&size.to_be_bytes());
    b
}

fn length(o: &Opener, b: &Vec<u8>) -> u32 {
    let What::Clip { ms, .. } = o.ask(b).unwrap() else { panic!("it isn't a clip any more") };
    ms
}

fn what_was_cut_off_does_not_play() {
    let o = opener();
    // The pictures begin at 1024, as the first one has to wait for others to be decoded.
    let end = with_lists(&[(1000, 1024 + 12800)], &[(1000, 48000)]);
    let middle = with_lists(&[(500, 1024), (500, 1024 + 19200)], &[(500, 1024), (500, 72000)]);
    for b in [end, middle] {
        assert_eq!(length(&o, &b), 1000);
        let (shown, late) = play(&o, b.clone(), 0.0, 1.0);
        assert!(shown <= 25 && shown + late >= 20, "{shown} pictures, {late} late");
        play(&o, b, 0.6, 1.0);
    }
}

fn sound_that_begins_late_is_late() {
    let b = with_lists(&[(2000, 1024)], &[(1500, -1), (2000, 1024)]);
    let o = opener();
    assert_eq!(length(&o, &b), 3500);
    // All the pictures come in time, although the sound that is next to them in the file plays later.
    let (shown, late) = play(&o, b, 0.0, 3.5);
    assert!(shown <= 50 && shown + late >= 45, "{shown} pictures, {late} late");
}

fn a_clip_shows_the_right_way_up() {
    let mut b = CLIP.to_vec();
    let head = b.windows(4).position(|w| w == b"tkhd").unwrap();
    let one = 65536i32.to_be_bytes();
    let minus = (-65536i32).to_be_bytes();
    let none = [0; 4];
    // A quarter to the right, as phones write it.
    b[head + 44..head + 64].copy_from_slice(&[none, one, none, minus, none].concat());
    let o = opener();
    let What::Clip { width: 90, height: 160, still, .. } = o.ask(&b).unwrap() else { panic!("{:?}", o.ask(&b)) };
    let turned = image::load_from_memory(&still).unwrap().into_luma8();
    let What::Clip { still, .. } = o.ask(&CLIP.to_vec()).unwrap() else { panic!() };
    let whole = image::load_from_memory(&still).unwrap().rotate90().into_luma8();
    assert_eq!(turned.dimensions(), (90, 160));
    let apart = turned.pixels().zip(whole.pixels()).map(|(a, b)| u64::from(a.0[0].abs_diff(b.0[0]))).sum::<u64>();
    assert!(apart / (90 * 160) < 6, "{}", apart / (90 * 160));
}

fn sound_that_cannot_be_played_is_told() {
    let o = opener();
    for (name, told) in [(b"mp4a", false), (b"ac-4", true)] {
        let mut b = CLIP.to_vec();
        let at = b.windows(4).rposition(|w| w == b"mp4a").unwrap();
        b[at..at + 4].copy_from_slice(name);
        assert!((1950..2100).contains(&length(&o, &b)));
        let c = Clip::start(&o, Arc::new(b), 0.0, Box::new(Shared(Arc::default()))).unwrap();
        let begin = Instant::now();
        while c.picture().is_none() && begin.elapsed() < Duration::from_secs(5) {
            c.serial();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(c.is_mute(), told);
    }
}

fn nothing_gets_out() {
    let dir = std::env::temp_dir().join(format!("warble-lock-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let secret = dir.join("secret");
    std::fs::write(&secret, "key").unwrap();
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = port.local_addr().unwrap().to_string();
    let program = if cfg!(windows) { r"C:\Windows\System32\whoami.exe" } else { "/bin/ls" };
    let new = dir.join("new");
    let exe = std::env::current_exe().unwrap();
    let gets_out = |how: &str, what: &str| {
        Opener::new(exe.clone(), vec!["--try".into(), how.into(), what.into()]).ask(&vec![0u8; 9]).is_ok()
    };
    assert!(gets_out("nothing", "-"), "the trial itself has to work");
    for (how, what) in [
        ("read", secret.to_str().unwrap()),
        ("write", new.to_str().unwrap()),
        ("list", dir.to_str().unwrap()),
        ("call", &port),
        ("start", program),
    ] {
        assert!(!gets_out(how, what), "it could {how}");
    }
    assert!(!new.exists());
    std::fs::remove_dir_all(&dir).unwrap();
}
