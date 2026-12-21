//! Drawing the contact card at exactly 240×240: the text with Pango on a
//! Cairo surface, black on white whatever the app's style, and the QR
//! code's modules straight into the pixels, a whole number of pixels each
//! and with no smoothing.

use super::{choose_ec, ContactCard, Ec, LineKind, MARGIN, SIDE};
use gtk::{cairo, pango};
use qrcode::{Color, EcLevel, QrCode, Version};

/// Space left and right of the text, in pixels.
const SIDE_MARGIN: f64 = 8.0;
/// A line too wide shrinks to no less than this share of its size, then
/// is cut short with an ellipsis.
const MIN_WIDTH_SCALE: f64 = 0.8;

/// A drawn contact card.
#[derive(Clone, Debug)]
pub struct Drawn {
    /// 240×240 pixels, rows from the top, 3 bytes (RGB) each.
    pub rgb: Vec<u8>,
    /// The QR code's version (1–40) and error correction.
    pub version: i16,
    pub ec: Ec,
    /// Pixels per module.
    pub module: u32,
    /// Text lines left out for lack of room.
    pub left_out: usize,
}

/// The QR code for `data` at `level`, if it fits.
fn qr(data: &str, level: EcLevel) -> Option<QrCode> {
    QrCode::with_error_correction_level(data.as_bytes(), level).ok()
}

fn font(kind: LineKind, px: f64) -> pango::FontDescription {
    let mut f = pango::FontDescription::from_string("Sans");
    f.set_weight(match kind {
        LineKind::Name => pango::Weight::Bold,
        LineKind::Heading => pango::Weight::Semibold,
        LineKind::Detail => pango::Weight::Normal,
    });
    f.set_absolute_size(px * f64::from(pango::SCALE));
    f
}

/// A one-line Pango layout of `text` at `px`, without wrapping.
fn line_layout(ctx: &pango::Context, kind: LineKind, text: &str, px: f64) -> pango::Layout {
    let layout = pango::Layout::new(ctx);
    layout.set_font_description(Some(&font(kind, px)));
    layout.set_single_paragraph_mode(true);
    layout.set_text(text);
    layout
}

fn drawing_error(e: impl std::fmt::Display) -> String {
    format!("Could not draw the card: {e}")
}

/// Draw `card`. Fails when every field is empty or the data is too long
/// for a QR code.
pub fn draw(card: &ContactCard) -> Result<Drawn, String> {
    let data = card
        .mecard()
        .ok_or("Fill in a name, an email address, or a phone number.")?;
    let at_m = qr(&data, EcLevel::M);
    let at_l = qr(&data, EcLevel::L).ok_or("The details are too long for a QR code.")?;

    let side = SIDE as i32;
    let mut surface =
        cairo::ImageSurface::create(cairo::Format::Rgb24, side, side).map_err(drawing_error)?;
    let cr = cairo::Context::new(&surface).map_err(drawing_error)?;
    let ctx = pangocairo::functions::create_context(&cr);
    // Grayscale smoothing for the text, so no colored fringes.
    let mut options = cairo::FontOptions::new().map_err(drawing_error)?;
    options.set_antialias(cairo::Antialias::Gray);
    options.set_hint_metrics(cairo::HintMetrics::Off);
    pangocairo::functions::context_set_font_options(&ctx, Some(&options));

    cr.set_source_rgb(1.0, 1.0, 1.0);
    cr.paint().map_err(drawing_error)?;

    // Each line's natural height, for the layout.
    let lines = card.lines();
    let natural: Vec<(LineKind, f64)> = lines
        .iter()
        .map(|(kind, text)| {
            let l = line_layout(&ctx, *kind, text, kind.size());
            (*kind, f64::from(l.pixel_extents().1.height()))
        })
        .collect();
    let (ec, plan) = choose_ec(
        at_m.as_ref().map(|q| q.width() as u32),
        at_l.width() as u32,
        &natural,
    );
    let code = match (ec, at_m) {
        (Ec::M, Some(m)) => m,
        _ => at_l,
    };

    // The text, centered in the space above the QR code and clipped to it,
    // so it can never reach the quiet zone.
    cr.rectangle(0.0, 0.0, f64::from(SIDE), f64::from(plan.text_bottom));
    cr.clip();
    cr.set_source_rgb(0.0, 0.0, 0.0);
    let width = f64::from(SIDE) - 2.0 * SIDE_MARGIN;
    let kept: Vec<_> = lines
        .iter()
        .zip(&natural)
        .zip(&plan.kept)
        .filter(|(_, k)| **k)
        .map(|((line, (_, h)), _)| (line, h * plan.scale))
        .collect();
    let total: f64 = kept.iter().map(|(_, h)| h).sum();
    let room = f64::from(plan.text_bottom.saturating_sub(MARGIN));
    let mut y = f64::from(MARGIN) + ((room - total) / 2.0).max(0.0);
    for ((kind, text), line_height) in kept {
        let mut px = kind.size() * plan.scale;
        let natural_width = f64::from(line_layout(&ctx, *kind, text, px).pixel_extents().1.width());
        if natural_width > width {
            px *= (width / natural_width).max(MIN_WIDTH_SCALE);
        }
        let layout = line_layout(&ctx, *kind, text, px);
        layout.set_width((width * f64::from(pango::SCALE)) as i32);
        layout.set_ellipsize(pango::EllipsizeMode::End);
        layout.set_alignment(pango::Alignment::Center);
        let drawn = f64::from(layout.pixel_extents().1.height());
        cr.move_to(SIDE_MARGIN, y + (line_height - drawn) / 2.0);
        pangocairo::functions::show_layout(&cr, &layout);
        y += line_height;
    }
    drop(cr);
    surface.flush();

    let stride = surface.stride() as usize;
    let pixels = surface.data().map_err(drawing_error)?;
    let mut rgb = Vec::with_capacity((SIDE * SIDE * 3) as usize);
    for row in pixels.chunks(stride).take(SIDE as usize) {
        for px in row[..SIDE as usize * 4].as_chunks::<4>().0 {
            // RGB24 is one native-endian 32-bit word per pixel, xRGB.
            let v = u32::from_ne_bytes(*px);
            rgb.extend_from_slice(&[(v >> 16) as u8, (v >> 8) as u8, v as u8]);
        }
    }

    // The modules: whole pixels, black on white.
    let w = code.width();
    let m = plan.module as usize;
    for (i, color) in code.to_colors().into_iter().enumerate() {
        let shade = if color == Color::Dark { 0 } else { 255 };
        let (mx, my) = (i % w, i / w);
        for dy in 0..m {
            let y = plan.qr_y as usize + my * m + dy;
            let x = plan.qr_x as usize + mx * m;
            let at = (y * SIDE as usize + x) * 3;
            rgb[at..at + 3 * m].fill(shade);
        }
    }
    let version = match code.version() {
        Version::Normal(v) | Version::Micro(v) => v,
    };
    Ok(Drawn {
        rgb,
        version,
        ec,
        module: plan.module,
        left_out: plan.kept.iter().filter(|k| !**k).count(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contact_card::QUIET;

    fn example() -> ContactCard {
        ContactCard {
            selected: true,
            name: Some("Alex Example".into()),
            email: Some("alex@example.com".into()),
            phone: "+1 415-555-0132".into(),
            ..ContactCard::default()
        }
    }

    fn gray(d: &Drawn, x: usize, y: usize) -> u8 {
        d.rgb[(y * SIDE as usize + x) * 3]
    }

    /// Decode the QR code in the drawn pixels.
    fn decode(d: &Drawn) -> String {
        let side = SIDE as usize;
        let mut img = rqrr::PreparedImage::prepare_from_greyscale(side, side, |x, y| gray(d, x, y));
        let grids = img.detect_grids();
        assert_eq!(grids.len(), 1, "one QR code");
        grids[0].decode().expect("the QR code decodes").1
    }

    #[test]
    fn a_typical_card_scans_and_stays_crisp() {
        let card = example();
        let d = draw(&card).unwrap();
        assert_eq!(d.rgb.len(), (SIDE * SIDE * 3) as usize);
        // Every line fits, the heading included.
        assert_eq!((d.version, d.ec, d.module, d.left_out), (5, Ec::M, 4, 0));
        assert_eq!(decode(&d), card.mecard().unwrap());

        // The QR code and its quiet zone hold only black and white, and the
        // top of the quiet zone is white all across: no text reaches it.
        let width = (17 + 4 * d.version) as usize;
        let block = (width + 2 * QUIET as usize) * d.module as usize;
        let top = SIDE as usize - block;
        let left = (SIDE as usize - block) / 2;
        for y in top..SIDE as usize {
            for x in left..left + block {
                let v = gray(&d, x, y);
                assert!(v == 0 || v == 255, "({x}, {y}) is {v}");
            }
        }
        for y in top..top + QUIET as usize * d.module as usize {
            for x in 0..SIDE as usize {
                assert_eq!(gray(&d, x, y), 255, "({x}, {y})");
            }
        }
        // There is text above.
        assert!((0..top).any(|y| (0..SIDE as usize).any(|x| gray(&d, x, y) < 128)));
    }

    #[test]
    fn without_text_the_code_fills_the_screen_and_scans() {
        let card = ContactCard {
            heading: String::new(),
            show_name: false,
            show_email: false,
            show_phone: false,
            ..example()
        };
        let d = draw(&card).unwrap();
        assert_eq!(d.ec, Ec::M);
        assert!(d.module >= 4);
        assert_eq!(decode(&d), card.mecard().unwrap());
    }

    #[test]
    fn long_text_is_cut_short_and_still_scans() {
        let card = ContactCard {
            name: Some("Maximiliana Alexandrina Featherstonehaugh-Cholmondeley".into()),
            ..example()
        };
        let d = draw(&card).unwrap();
        assert!(d.module >= 4, "{d:?}");
        assert_eq!(decode(&d), card.mecard().unwrap());
    }

    #[test]
    fn the_jpeg_keeps_the_code_readable() {
        use prime_proto::screensaver::picture;
        let card = example();
        let d = draw(&card).unwrap();
        let (jpeg, quality) = picture::encode_rgb(d.rgb, &picture::SHARP_QUALITIES).unwrap();
        assert_eq!(quality, 95);
        assert!(jpeg.len() < prime_proto::screensaver::MAX_JPEG);
        // Decoded again, as the charger will show it.
        let back = picture::decode(jpeg.jpeg())
            .unwrap()
            .image
            .to_luma8()
            .into_raw();
        let side = SIDE as usize;
        let mut img =
            rqrr::PreparedImage::prepare_from_greyscale(side, side, |x, y| back[y * side + x]);
        let grids = img.detect_grids();
        assert_eq!(grids[0].decode().unwrap().1, card.mecard().unwrap());
    }
}
