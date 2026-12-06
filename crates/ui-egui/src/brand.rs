//! The first-party Botanical logo and monochrome 5-petal mark, cached as textures.

const LOGO: &[u8] = include_bytes!("../../../assets/app-icon/botanical-macos-512.png");

/// Normalized `[0, 1] × [0, 1]` outlines of the 5 Botanical petals (derived from `assets/app-icon/botanical.svg`).
const PETALS: &[&[(f32, f32)]] = &[
    &[
        (0.4968, 0.0515),
        (0.5273, 0.0516),
        (0.5748, 0.0646),
        (0.6080, 0.0834),
        (0.6425, 0.1123),
        (0.6696, 0.1437),
        (0.6898, 0.1787),
        (0.7045, 0.2168),
        (0.7109, 0.2520),
        (0.7111, 0.2874),
        (0.7057, 0.3206),
        (0.6876, 0.3679),
        (0.6728, 0.3921),
        (0.6464, 0.4243),
        (0.6191, 0.4489),
        (0.5811, 0.4760),
        (0.5467, 0.4915),
        (0.5245, 0.4899),
        (0.5100, 0.4775),
        (0.4869, 0.3910),
        (0.3902, 0.2192),
        (0.3797, 0.1728),
        (0.3800, 0.1497),
        (0.3859, 0.1263),
        (0.3972, 0.1047),
        (0.4121, 0.0874),
        (0.4457, 0.0654),
        (0.4745, 0.0552),
    ],
    &[
        (0.2386, 0.2960),
        (0.2753, 0.2971),
        (0.3320, 0.3115),
        (0.3628, 0.3282),
        (0.3986, 0.3553),
        (0.4301, 0.3909),
        (0.4506, 0.4232),
        (0.4634, 0.4535),
        (0.4677, 0.4805),
        (0.4650, 0.4955),
        (0.4434, 0.5146),
        (0.3533, 0.5244),
        (0.3140, 0.5379),
        (0.2162, 0.5913),
        (0.1805, 0.6070),
        (0.1494, 0.6129),
        (0.1052, 0.6037),
        (0.0839, 0.5904),
        (0.0687, 0.5736),
        (0.0585, 0.5594),
        (0.0449, 0.5275),
        (0.0402, 0.4873),
        (0.0499, 0.4364),
        (0.0771, 0.3879),
        (0.1015, 0.3604),
        (0.1300, 0.3368),
        (0.1806, 0.3090),
    ],
    &[
        (0.8229, 0.3645),
        (0.8662, 0.3677),
        (0.9003, 0.3827),
        (0.9294, 0.4110),
        (0.9520, 0.4546),
        (0.9600, 0.5057),
        (0.9537, 0.5548),
        (0.9334, 0.6007),
        (0.9137, 0.6266),
        (0.8983, 0.6404),
        (0.8664, 0.6617),
        (0.8364, 0.6731),
        (0.7851, 0.6796),
        (0.7497, 0.6764),
        (0.7082, 0.6659),
        (0.6535, 0.6426),
        (0.6047, 0.6134),
        (0.5677, 0.5834),
        (0.5561, 0.5645),
        (0.5545, 0.5500),
        (0.5605, 0.5349),
        (0.5695, 0.5272),
        (0.6309, 0.4947),
        (0.7481, 0.3938),
        (0.7912, 0.3718),
    ],
    &[
        (0.4132, 0.5554),
        (0.4357, 0.5571),
        (0.4531, 0.5656),
        (0.4617, 0.5766),
        (0.4657, 0.5917),
        (0.4634, 0.6139),
        (0.4476, 0.6631),
        (0.4431, 0.6911),
        (0.4423, 0.7411),
        (0.4520, 0.8510),
        (0.4426, 0.8835),
        (0.4221, 0.9113),
        (0.4009, 0.9263),
        (0.3762, 0.9377),
        (0.3245, 0.9468),
        (0.2727, 0.9382),
        (0.2485, 0.9263),
        (0.2282, 0.9112),
        (0.2104, 0.8900),
        (0.1951, 0.8622),
        (0.1861, 0.8321),
        (0.1821, 0.8009),
        (0.1842, 0.7687),
        (0.1915, 0.7372),
        (0.2225, 0.6756),
        (0.2482, 0.6436),
        (0.2824, 0.6128),
        (0.3471, 0.5735),
        (0.3755, 0.5628),
    ],
    &[
        (0.5251, 0.6013),
        (0.5465, 0.6024),
        (0.5588, 0.6094),
        (0.6251, 0.6601),
        (0.7283, 0.7259),
        (0.7474, 0.7398),
        (0.7842, 0.7806),
        (0.8023, 0.8209),
        (0.8046, 0.8556),
        (0.7958, 0.8856),
        (0.7826, 0.9050),
        (0.7656, 0.9205),
        (0.7318, 0.9383),
        (0.7008, 0.9468),
        (0.6652, 0.9492),
        (0.6304, 0.9453),
        (0.6006, 0.9364),
        (0.5731, 0.9221),
        (0.5455, 0.8997),
        (0.5242, 0.8759),
        (0.4985, 0.8301),
        (0.4855, 0.7911),
        (0.4791, 0.7519),
        (0.4779, 0.7151),
        (0.4842, 0.6653),
        (0.4940, 0.6337),
        (0.5060, 0.6124),
    ],
];

fn wordmark(ctx: &egui::Context) -> Option<egui::TextureHandle> {
    let id = egui::Id::unique("botanical-logo");
    if let Some(t) = ctx.data(|d| d.get_temp::<egui::TextureHandle>(id)) {
        return Some(t);
    }
    let img = image::load_from_memory_with_format(LOGO, image::ImageFormat::Png).ok()?.to_rgba8();
    let color = egui::ColorImage::from_rgba_unmultiplied([img.width() as usize, img.height() as usize], img.as_raw());
    let tex = ctx.load_texture("botanical-logo", color, egui::TextureOptions::LINEAR);
    ctx.data_mut(|d| d.insert_temp(id, tex.clone()));
    Some(tex)
}

/// Rasterize the 5-petal silhouette once into a supersampled white-alpha texture so it can be tinted
/// cleanly in any theme and scaled smoothly from header icons to project cards.
fn petals_texture(ctx: &egui::Context) -> egui::TextureHandle {
    let id = egui::Id::unique("botanical-petals");
    if let Some(tex) = ctx.data(|d| d.get_temp::<egui::TextureHandle>(id)) {
        return tex;
    }
    const SIZE: usize = 192;
    const SUB: usize = 4;
    let mut coverage = vec![0u16; SIZE * SIZE];
    let mut xs = Vec::with_capacity(16);
    for y in 0..SIZE {
        for sy in 0..SUB {
            let fy = (y as f32 + (sy as f32 + 0.5) / SUB as f32) / SIZE as f32;
            for petal in PETALS {
                xs.clear();
                let n = petal.len();
                for i in 0..n {
                    let (x0, y0) = petal[i];
                    let (x1, y1) = petal[(i + 1) % n];
                    if (y0 <= fy && y1 > fy) || (y1 <= fy && y0 > fy) {
                        let t = (fy - y0) / (y1 - y0);
                        xs.push(x0 + t * (x1 - x0));
                    }
                }
                xs.sort_by(f32::total_cmp);
                for &[x_a, x_b] in xs.as_chunks::<2>().0 {
                    let a = (x_a * (SIZE * SUB) as f32).clamp(0.0, (SIZE * SUB) as f32) as usize;
                    let b = (x_b * (SIZE * SUB) as f32).clamp(0.0, (SIZE * SUB) as f32) as usize;
                    for sx in a..b {
                        let px = sx / SUB;
                        if px < SIZE {
                            coverage[y * SIZE + px] = coverage[y * SIZE + px].saturating_add(1);
                        }
                    }
                }
            }
        }
    }
    let max_cov = (SUB * SUB) as f32;
    let mut rgba = Vec::with_capacity(SIZE * SIZE * 4);
    for cov in coverage {
        let a = ((cov as f32 / max_cov).clamp(0.0, 1.0) * 255.0).round() as u8;
        rgba.extend_from_slice(&[255, 255, 255, a]);
    }
    let color = egui::ColorImage::from_rgba_unmultiplied([SIZE, SIZE], &rgba);
    let tex = ctx.load_texture("botanical-petals", color, egui::TextureOptions::LINEAR);
    ctx.data_mut(|d| d.insert_temp(id, tex.clone()));
    tex
}

/// Draw the full Botanical app icon `height` points tall with its left edge at `left_center`.
pub fn paint_logo(ui: &egui::Ui, left_center: egui::Pos2, height: f32) -> Option<egui::Rect> {
    let tex = wordmark(ui.ctx())?;
    let [w, h] = tex.size();
    let width = height * w as f32 / h.max(1) as f32;
    let r = egui::Rect::from_min_size(egui::pos2(left_center.x, left_center.y - height / 2.0), egui::vec2(width, height));
    ui.painter().image(tex.id(), r, egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), egui::Color32::WHITE);
    Some(r)
}

/// Draw the monochrome 5-petal Botanical flower mark inside `rect`, tinted with `tint`.
pub fn paint_petals(painter: &egui::Painter, ctx: &egui::Context, rect: egui::Rect, tint: egui::Color32) {
    let tex = petals_texture(ctx);
    painter.image(tex.id(), rect, egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), tint);
}
