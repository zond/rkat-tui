//! Image previews in the side pane, drawn with the half-block picker (a
//! test never asks the terminal anything: the picker is injected, and
//! `TestBackend` cannot show Kitty graphics, which these tests do not
//! cover): the picture's cells, the title row, each refusal, the tab's
//! life (a decode that comes back after its tab closed), `ui.images`.

use super::*;
use crate::config::ImagesMode;
use crate::daemon::protocol::{FilePreview, ImageFormat, PreviewedFile};
use crate::ui::images::{ImageJob, ImageProtocol, ImageSupport};
use ratatui::buffer::Buffer;
use ratatui::style::Color;
use ratatui_image::picker::Picker;

const PANE_X: u16 = 72;

fn draw(app: &mut App) -> Buffer {
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 24)).unwrap();
    terminal
        .draw(|f| render::draw_at(f, app, Instant::now()))
        .unwrap();
    terminal.backend().buffer().clone()
}

fn cells(buffer: &Buffer, y: u16) -> String {
    (PANE_X..120)
        .map(|x| buffer[(x, y)].symbol())
        .collect::<String>()
        .trim_end()
        .to_string()
}

/// The tab's body (under its title row) as one line of words.
fn body(buffer: &Buffer) -> String {
    (2..buffer.area.height)
        .map(|y| cells(buffer, y))
        .collect::<Vec<_>>()
        .join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn pane_app(mode: ImagesMode) -> App {
    let mut app = App::new(StatusInfo::default())
        .with_sidebar(true)
        .with_images(mode);
    draw(&mut app);
    app
}

/// A `w`×`h` PNG of one colour, made here (no fixture file).
fn png(w: u32, h: u32, rgb: [u8; 3]) -> Vec<u8> {
    let image = image::RgbImage::from_pixel(w, h, image::Rgb(rgb));
    let mut bytes = std::io::Cursor::new(Vec::new());
    image.write_to(&mut bytes, image::ImageFormat::Png).unwrap();
    bytes.into_inner()
}

fn image_preview(name: &str, format: ImageFormat, bytes: Option<&[u8]>, len: u64) -> FilePreview {
    FilePreview::Image {
        file: PreviewedFile {
            path: format!("/w/{name}").into(),
            display: name.to_string(),
            len,
            modified_ms: Some(1),
        },
        format,
        base64: bytes.map(|bytes| std::sync::Arc::from(crate::hex::base64_encode(bytes))),
        too_large: bytes.is_none() && format.drawable(),
    }
}

/// `/open name` answered with `preview`: the tab's id.
fn open_image(app: &mut App, name: &str, preview: FilePreview) -> u64 {
    let fx = submit(app, &format!("/open {name}"));
    let id = fx
        .iter()
        .find_map(|effect| match effect {
            Effect::Preview { id, .. } => Some(*id),
            _ => None,
        })
        .unwrap();
    app.update(Msg::Previewed {
        id,
        read: Ok(preview),
    });
    id
}

/// The decodes a frame asked for.
fn jobs(app: &mut App) -> Vec<ImageJob> {
    app.take_local()
        .into_iter()
        .filter_map(|local| match local {
            LocalEffect::DecodeImage(job) => Some(job),
            _ => None,
        })
        .collect()
}

/// Run the asked decodes as the UI loop does, with the half-block picker.
fn decode_all(app: &mut App) -> usize {
    decode_with(app, &Picker::halfblocks())
}

/// Run the asked decodes as the UI loop does, with `picker`.
fn decode_with(app: &mut App, picker: &Picker) -> usize {
    let asked = jobs(app);
    let n = asked.len();
    for job in asked {
        let result = crate::ui::images::decode(&job, picker);
        app.update(Msg::ImageDecoded {
            tab: job.tab,
            key: job.key,
            result,
        });
    }
    n
}

/// An image is decoded off the UI thread once its cells are known, then
/// drawn in half-blocks in the tab's body with its colours; its title row
/// says its format, pixel size and file size.
#[test]
fn an_image_is_drawn_in_half_blocks_with_its_colours() {
    let mut app = pane_app(ImagesMode::Auto);
    let bytes = png(40, 40, [255, 0, 0]);
    open_image(
        &mut app,
        "red.png",
        image_preview("red.png", ImageFormat::Png, Some(&bytes), 300),
    );
    let buffer = draw(&mut app);
    assert!(
        cells(&buffer, 2).contains("drawing…"),
        "{}",
        cells(&buffer, 2)
    );
    assert_eq!(decode_all(&mut app), 1);
    let buffer = draw(&mut app);
    assert!(jobs(&mut app).is_empty(), "decoded once for this size");
    let title = cells(&buffer, 1);
    assert!(
        title.contains("red.png · PNG · 40×40 px · 300 bytes"),
        "{title}"
    );
    let red = (2..24).any(|y| {
        (PANE_X..120).any(|x| {
            let cell = &buffer[(x, y)];
            cell.fg == Color::Rgb(255, 0, 0) || cell.bg == Color::Rgb(255, 0, 0)
        })
    });
    assert!(red, "the picture's colour is in the body");
    // Never enlarged: 40 pixels are 4 cells of the half-block picker's
    // 10-pixel width, though the tab has 48.
    let is_red = |x: u16, y: u16| {
        let cell = &buffer[(x, y)];
        cell.bg == Color::Rgb(255, 0, 0) || cell.fg == Color::Rgb(255, 0, 0)
    };
    let wide = (2..24)
        .map(|y| (PANE_X..120).filter(|x| is_red(*x, y)).count())
        .max()
        .unwrap();
    assert!((1..=4).contains(&wide), "{wide}");
}

/// What is not drawn says why: a format the pane does not draw, a file
/// over the image cap, a header over the pixel limit, a corrupt file; a
/// failure stays until F5, which asks again.
#[test]
fn each_refusal_says_why() {
    let mut app = pane_app(ImagesMode::Auto);
    open_image(
        &mut app,
        "a.bmp",
        image_preview("a.bmp", ImageFormat::Bmp, None, 2048),
    );
    let buffer = draw(&mut app);
    assert!(
        body(&buffer).contains("draws PNG, JPEG, GIF"),
        "{}",
        body(&buffer)
    );
    assert!(jobs(&mut app).is_empty());
    open_image(
        &mut app,
        "big.png",
        image_preview("big.png", ImageFormat::Png, None, 9 * 1024 * 1024),
    );
    let buffer = draw(&mut app);
    assert!(
        body(&buffer).contains("over the 8.0 MiB"),
        "{}",
        body(&buffer)
    );
    // A header that claims 10000×7000 pixels: refused before decoding.
    let huge = png_header(10_000, 7_000, 8, 2);
    let id = open_image(
        &mut app,
        "huge.png",
        image_preview("huge.png", ImageFormat::Png, Some(&huge), 33),
    );
    draw(&mut app);
    decode_all(&mut app);
    let buffer = draw(&mut app);
    let text = body(&buffer);
    assert!(
        text.contains("10000×7000 pixels: more than the 32"),
        "{text}"
    );
    // Corrupt.
    let mut corrupt = b"\x89PNG\r\n\x1a\n".to_vec();
    corrupt.extend_from_slice(b"not a png at all");
    open_image(
        &mut app,
        "bad.png",
        image_preview("bad.png", ImageFormat::Png, Some(&corrupt), 24),
    );
    draw(&mut app);
    decode_all(&mut app);
    let buffer = draw(&mut app);
    let text = body(&buffer);
    assert!(text.contains("not a readable PNG image"), "{text}");
    assert!(
        jobs(&mut app).is_empty(),
        "a failure is not asked again by itself"
    );
    // F5 asks again.
    app.sidebar.tab = crate::ui::sidebar::PaneTab::File(id);
    app.update(Msg::Key(KeyEvent::new(KeyCode::F(5), KeyModifiers::NONE)));
    app.update(Msg::Previewed {
        id,
        read: Ok(image_preview("huge.png", ImageFormat::Png, Some(&huge), 33)),
    });
    draw(&mut app);
    assert_eq!(jobs(&mut app).len(), 1, "F5 asked again");
}

/// A PNG of just a signature and an IHDR chunk claiming `w`×`h` at `depth`
/// bits of colour type `colour` (2 RGB, 6 RGBA).
fn png_header(w: u32, h: u32, depth: u8, colour: u8) -> Vec<u8> {
    let mut chunk = b"IHDR".to_vec();
    chunk.extend_from_slice(&w.to_be_bytes());
    chunk.extend_from_slice(&h.to_be_bytes());
    chunk.extend_from_slice(&[depth, colour, 0, 0, 0]);
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    out.extend_from_slice(&13u32.to_be_bytes());
    out.extend_from_slice(&chunk);
    out.extend_from_slice(&crc32(&chunk).to_be_bytes());
    // An empty IDAT and IEND: the header reader stops at the first IDAT.
    for name in [b"IDAT", b"IEND"] {
        out.extend_from_slice(&0u32.to_be_bytes());
        out.extend_from_slice(name);
        out.extend_from_slice(&crc32(name).to_be_bytes());
    }
    out
}

/// CRC-32 (IEEE), bit by bit.
fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

/// A decode that comes back after its tab closed is dropped; one for an
/// older size is dropped too, and the tab asks for its size again.
#[test]
fn a_late_decode_is_dropped() {
    let mut app = pane_app(ImagesMode::Auto);
    let bytes = png(20, 20, [0, 0, 255]);
    let id = open_image(
        &mut app,
        "b.png",
        image_preview("b.png", ImageFormat::Png, Some(&bytes), 100),
    );
    draw(&mut app);
    let asked = jobs(&mut app);
    assert_eq!(asked.len(), 1);
    app.update(alt_key('o'));
    app.update(ctrl('w'));
    assert!(app.sidebar.files.tab(id).is_none());
    let job = &asked[0];
    app.update(Msg::ImageDecoded {
        tab: job.tab,
        key: job.key,
        result: crate::ui::images::decode(job, &Picker::halfblocks()),
    });
    assert!(
        app.sidebar.files.tab(id).is_none(),
        "nothing came back to life"
    );
    // A decode for another size than the one asked is dropped.
    let id = open_image(
        &mut app,
        "b.png",
        image_preview("b.png", ImageFormat::Png, Some(&bytes), 100),
    );
    draw(&mut app);
    let job = jobs(&mut app).remove(0);
    let mut other = job.key;
    other.cols += 1;
    app.update(Msg::ImageDecoded {
        tab: id,
        key: other,
        result: crate::ui::images::decode(&job, &Picker::halfblocks()),
    });
    assert!(app.sidebar.files.tab(id).unwrap().image.ready.is_none());
}

fn alt_key(c: char) -> Msg {
    Msg::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT))
}

/// `ui.images = off`: the tab says the kind and size, nothing is decoded;
/// `halfblocks`: decoded in half-blocks though the terminal draws Kitty
/// graphics; and the setting's push changes it live.
#[test]
fn ui_images_off_and_halfblocks() {
    let bytes = png(20, 20, [0, 255, 0]);
    let mut app = pane_app(ImagesMode::Off);
    open_image(
        &mut app,
        "g.png",
        image_preview("g.png", ImageFormat::Png, Some(&bytes), 100),
    );
    let buffer = draw(&mut app);
    assert!(
        body(&buffer).contains("ui.images = off draws none"),
        "{}",
        body(&buffer)
    );
    assert!(jobs(&mut app).is_empty());
    app.update(Msg::Setting {
        key: "ui.images".into(),
        value: Some("halfblocks".into()),
    });
    app.set_image_support(kitty_support());
    draw(&mut app);
    let asked = jobs(&mut app);
    assert_eq!(asked.len(), 1);
    assert!(asked[0].key.halfblocks, "half-blocks though Kitty answered");
    // Kitty answered and `auto`: Kitty (once the decode in flight is
    // back, the frame asks for the new protocol).
    app.update(Msg::Setting {
        key: "ui.images".into(),
        value: Some("auto".into()),
    });
    draw(&mut app);
    assert!(jobs(&mut app).is_empty(), "one decode in flight");
    for job in asked {
        app.update(Msg::ImageDecoded {
            tab: job.tab,
            key: job.key,
            result: crate::ui::images::decode(&job, &Picker::halfblocks()),
        });
    }
    draw(&mut app);
    let asked = jobs(&mut app);
    assert_eq!(asked.len(), 1);
    assert!(!asked[0].key.halfblocks);
}

/// The terminal answered Kitty graphics.
fn kitty_support() -> ImageSupport {
    ImageSupport {
        protocol: ImageProtocol::Kitty,
        queried: true,
        askable: true,
    }
}

/// The title row of a 240-column screen (wide enough for all of it).
fn wide_title(app: &mut App) -> String {
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(240, 24)).unwrap();
    terminal
        .draw(|f| render::draw_at(f, app, Instant::now()))
        .unwrap();
    let buffer = terminal.backend().buffer().clone();
    (0..240).map(|x| buffer[(x, 1)].symbol()).collect()
}

/// The terminal was not asked this run under `auto` (the pane was off at
/// start, or the setting was `halfblocks` then and is `auto` now): the
/// title row says a restart with the pane on draws better; not when it
/// could not have been asked (not a terminal, tmux, `NO_COLOR`), nor when
/// it was.
#[test]
fn a_run_that_did_not_ask_says_to_restart_with_the_pane_on() {
    let bytes = png(20, 20, [0, 255, 0]);
    let unasked = ImageSupport {
        protocol: ImageProtocol::Halfblocks,
        queried: false,
        askable: true,
    };
    let mut app = pane_app(ImagesMode::Auto);
    app.set_image_support(unasked);
    open_image(
        &mut app,
        "g.png",
        image_preview("g.png", ImageFormat::Png, Some(&bytes), 100),
    );
    let title = wide_title(&mut app);
    assert!(title.contains("restart with the side pane on"), "{title}");
    // Started under `halfblocks`, switched to `auto` live.
    let mut app = pane_app(ImagesMode::Halfblocks);
    app.set_image_support(unasked);
    open_image(
        &mut app,
        "g.png",
        image_preview("g.png", ImageFormat::Png, Some(&bytes), 100),
    );
    let title = wide_title(&mut app);
    assert!(!title.contains("restart"), "{title}");
    app.update(Msg::Setting {
        key: "ui.images".into(),
        value: Some("auto".into()),
    });
    let title = wide_title(&mut app);
    assert!(title.contains("restart with the side pane on"), "{title}");
    // Asked, or never askable: no hint.
    for support in [
        ImageSupport {
            queried: true,
            ..unasked
        },
        ImageSupport {
            askable: false,
            ..unasked
        },
    ] {
        app.set_image_support(support);
        let title = wide_title(&mut app);
        assert!(!title.contains("restart"), "{title}");
    }
}

/// While a dialog is open over the pane, a Kitty image is not drawn, and
/// the tab says so.
#[test]
fn a_kitty_image_is_not_drawn_under_a_dialog() {
    let mut app = pane_app(ImagesMode::Auto);
    app.set_image_support(kitty_support());
    let picker = crate::ui::images::kitty_picker((10, 20));
    let bytes = png(20, 20, [0, 255, 0]);
    open_image(
        &mut app,
        "g.png",
        image_preview("g.png", ImageFormat::Png, Some(&bytes), 100),
    );
    draw(&mut app);
    assert_eq!(decode_with(&mut app, &picker), 1);
    let text = body(&draw(&mut app));
    assert!(
        !text.contains("drawing") && !text.contains("behind the dialog"),
        "{text}"
    );
    app.update(Msg::Escalation(shell_prompt(), EscalationId(1)));
    let text = body(&draw(&mut app));
    assert!(text.contains("(behind the dialog)"), "{text}");
}

/// The picture of the shown tab `id` as last decoded: its key.
fn ready_key(app: &App, id: u64) -> Option<crate::ui::images::ImageKey> {
    app.sidebar
        .files
        .tab(id)
        .and_then(|tab| tab.image.ready.as_ref().map(|(key, _)| *key))
}

/// Back from outside the alternate screen (Ctrl-Z, the editor) or after a
/// full repaint, the terminal no longer holds a Kitty image: it is fitted
/// and sent again (a new screen epoch), and the old one is not drawn
/// meanwhile.
#[test]
fn images_are_sent_again_after_leaving_the_alternate_screen() {
    let mut app = pane_app(ImagesMode::Auto);
    app.set_image_support(kitty_support());
    let picker = crate::ui::images::kitty_picker((10, 20));
    let bytes = png(20, 20, [0, 255, 0]);
    let id = open_image(
        &mut app,
        "g.png",
        image_preview("g.png", ImageFormat::Png, Some(&bytes), 100),
    );
    draw(&mut app);
    assert_eq!(decode_with(&mut app, &picker), 1);
    draw(&mut app);
    assert!(jobs(&mut app).is_empty(), "decoded once");
    let before = ready_key(&app, id).unwrap();
    app.update(Msg::ScreenCleared);
    let text = body(&draw(&mut app));
    assert!(text.contains("drawing…"), "{text}");
    let asked = jobs(&mut app);
    assert_eq!(asked.len(), 1, "sent again");
    assert_ne!(asked[0].key.epoch, before.epoch);
    for job in asked {
        app.update(Msg::ImageDecoded {
            tab: job.tab,
            key: job.key,
            result: crate::ui::images::decode(&job, &picker),
        });
    }
    draw(&mut app);
    assert!(jobs(&mut app).is_empty());
    assert_ne!(ready_key(&app, id), Some(before));
    // Half-blocks are cells a repaint draws again: not decoded again.
    let mut app = pane_app(ImagesMode::Halfblocks);
    open_image(
        &mut app,
        "g.png",
        image_preview("g.png", ImageFormat::Png, Some(&bytes), 100),
    );
    draw(&mut app);
    decode_all(&mut app);
    app.update(Msg::ScreenCleared);
    draw(&mut app);
    assert!(jobs(&mut app).is_empty());
}

/// F5 on an image tab decodes and sends it again, its content unchanged.
#[test]
fn f5_sends_an_unchanged_image_again() {
    let mut app = pane_app(ImagesMode::Auto);
    app.set_image_support(kitty_support());
    let picker = crate::ui::images::kitty_picker((10, 20));
    let bytes = png(20, 20, [0, 255, 0]);
    let preview = image_preview("g.png", ImageFormat::Png, Some(&bytes), 100);
    let id = open_image(&mut app, "g.png", preview.clone());
    draw(&mut app);
    decode_with(&mut app, &picker);
    draw(&mut app);
    assert!(ready_key(&app, id).is_some());
    app.sidebar.tab = crate::ui::sidebar::PaneTab::File(id);
    app.update(Msg::Key(KeyEvent::new(KeyCode::F(5), KeyModifiers::NONE)));
    assert!(ready_key(&app, id).is_none(), "dropped at once");
    app.update(Msg::Previewed {
        id,
        read: Ok(preview),
    });
    draw(&mut app);
    assert_eq!(jobs(&mut app).len(), 1, "decoded again");
}

/// Resizes while a decode is in flight queue nothing more: the one in
/// flight is kept when it comes back (drawn while it fits), and the next
/// frame asks for the size then wanted, once. An area with no cells asks
/// for nothing.
#[test]
fn an_outdated_resize_decode_is_not_queued() {
    let mut app = pane_app(ImagesMode::Auto);
    let bytes = png(400, 400, [0, 0, 255]);
    let id = open_image(
        &mut app,
        "b.png",
        image_preview("b.png", ImageFormat::Png, Some(&bytes), 1000),
    );
    draw(&mut app);
    let first = jobs(&mut app);
    assert_eq!(first.len(), 1);
    let mut last = 0;
    for width in [110, 100, 130, 105] {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, 24)).unwrap();
        terminal
            .draw(|f| render::draw_at(f, &mut app, Instant::now()))
            .unwrap();
        last = width;
    }
    assert!(jobs(&mut app).is_empty(), "nothing queued while in flight");
    let job = &first[0];
    app.update(Msg::ImageDecoded {
        tab: job.tab,
        key: job.key,
        result: crate::ui::images::decode(job, &Picker::halfblocks()),
    });
    assert_eq!(ready_key(&app, id), Some(job.key), "kept though outdated");
    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(last, 24)).unwrap();
    terminal
        .draw(|f| render::draw_at(f, &mut app, Instant::now()))
        .unwrap();
    let asked = jobs(&mut app);
    assert_eq!(asked.len(), 1, "one more, for the last size");
    assert_ne!(asked[0].key.cols, job.key.cols);
    // No cells: no decode (the one in flight answered first).
    app.update(Msg::ImageDecoded {
        tab: asked[0].tab,
        key: asked[0].key,
        result: Err("dropped".into()),
    });
    app.sidebar.files.tab_mut(id).unwrap().image = Default::default();
    assert!(app.image_for(id, 0, 10).is_none());
    assert!(app.image_for(id, 10, 0).is_none());
    assert!(jobs(&mut app).is_empty());
}

/// Half-block images are RGB colours: under the `mono` theme (and with
/// `NO_COLOR`, or a `TERM` of few colours) none is drawn and the tab
/// says why.
#[test]
fn half_block_images_need_colours() {
    let mut app = pane_app(ImagesMode::Auto);
    app.update(Msg::Setting {
        key: "ui.theme".into(),
        value: Some("mono".into()),
    });
    let bytes = png(20, 20, [0, 255, 0]);
    open_image(
        &mut app,
        "g.png",
        image_preview("g.png", ImageFormat::Png, Some(&bytes), 100),
    );
    let text = body(&draw(&mut app));
    assert!(text.contains("the mono theme draws no colour"), "{text}");
    assert!(jobs(&mut app).is_empty(), "nothing decoded");
    // Kitty graphics are pixels of their own: drawn.
    app.set_image_support(kitty_support());
    let text = body(&draw(&mut app));
    assert!(text.contains("drawing…"), "{text}");
    assert_eq!(jobs(&mut app).len(), 1);
}

/// A JPEG and a WebP decode (made here with `image`'s encoders) to their
/// sizes.
#[test]
fn a_jpeg_and_a_webp_decode() {
    let rgb = image::RgbImage::from_pixel(30, 20, image::Rgb([200, 10, 10]));
    let rgba = image::RgbaImage::from_pixel(30, 20, image::Rgba([200, 10, 10, 255]));
    for (format, ours, bytes) in [
        (image::ImageFormat::Jpeg, ImageFormat::Jpeg, {
            let mut out = std::io::Cursor::new(Vec::new());
            rgb.write_to(&mut out, image::ImageFormat::Jpeg).unwrap();
            out.into_inner()
        }),
        (image::ImageFormat::WebP, ImageFormat::Webp, {
            let mut out = std::io::Cursor::new(Vec::new());
            rgba.write_to(&mut out, image::ImageFormat::WebP).unwrap();
            out.into_inner()
        }),
    ] {
        assert_eq!(ImageFormat::sniff(&bytes), Some(ours), "{format:?}");
        let decoded = crate::ui::images::decode(&job(ours, &bytes), &Picker::halfblocks()).unwrap();
        assert_eq!((decoded.width, decoded.height), (30, 20), "{format:?}");
    }
}

/// A job for `bytes` of `format`, 20×10 cells, half-blocks.
fn job(format: ImageFormat, bytes: &[u8]) -> ImageJob {
    ImageJob {
        tab: 1,
        key: crate::ui::images::ImageKey {
            content: 1,
            cols: 20,
            rows: 10,
            halfblocks: true,
            epoch: 0,
        },
        format,
        base64: std::sync::Arc::from(crate::hex::base64_encode(bytes)),
    }
}

/// An animated GIF (made here with `image`'s encoder: a red frame, then a
/// blue one) is drawn as its first frame.
#[test]
fn an_animated_gif_shows_its_first_frame() {
    use image::codecs::gif::{GifEncoder, Repeat};
    let mut out = Vec::new();
    {
        let mut encoder = GifEncoder::new(&mut out);
        encoder.set_repeat(Repeat::Infinite).unwrap();
        for rgba in [[255, 0, 0, 255], [0, 0, 255, 255]] {
            let frame = image::Frame::new(image::RgbaImage::from_pixel(8, 8, image::Rgba(rgba)));
            encoder.encode_frame(frame).unwrap();
        }
    }
    let mut app = pane_app(ImagesMode::Auto);
    open_image(
        &mut app,
        "a.gif",
        image_preview("a.gif", ImageFormat::Gif, Some(&out), 100),
    );
    draw(&mut app);
    assert_eq!(decode_all(&mut app), 1);
    let buffer = draw(&mut app);
    // The GIF's palette may shift a colour a little: red-ish or blue-ish.
    let has = |wanted: fn(u8, u8, u8) -> bool| {
        (2..24).any(|y| {
            (PANE_X..120).any(|x| {
                let cell = &buffer[(x, y)];
                [cell.fg, cell.bg]
                    .into_iter()
                    .any(|colour| matches!(colour, Color::Rgb(r, g, b) if wanted(r, g, b)))
            })
        })
    };
    assert!(
        has(|r, g, b| r > 200 && g < 60 && b < 60),
        "the first frame"
    );
    assert!(
        !has(|r, g, b| b > 200 && r < 60 && g < 60),
        "not the second"
    );
}

/// A 16-bit RGBA PNG just under the pixel cap needs more than the
/// decoder may allocate: refused in its own words, before decoding.
#[test]
fn decode_refuses_an_allocation_over_the_limit() {
    // 5600×5600 is 31.36 megapixels, 8 bytes each.
    let header = png_header(5600, 5600, 16, 6);
    let err = crate::ui::images::decode(&job(ImageFormat::Png, &header), &Picker::halfblocks())
        .unwrap_err();
    assert!(
        err.contains("decoding it would take more than the 192 MiB"),
        "{err}"
    );
}
