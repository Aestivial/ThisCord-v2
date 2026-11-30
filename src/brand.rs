pub fn icon_pixels(size: u32) -> Vec<u8> {
    let mut pixels = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            let x = (x as f32 + 0.5) / size as f32;
            let y = (y as f32 + 0.5) / size as f32;
            let dx = (x - 0.5).abs();
            let dy = (y - 0.5).abs();
            let radius = 0.18;
            let edge = 0.47 - radius;
            let distance = (dx - edge).max(0.0).hypot((dy - edge).max(0.0)) - radius;
            let alpha = (0.5 - distance * size as f32).clamp(0.0, 1.0);
            let segment =
                [0.12, 0.25, 0.42, 0.25, 0.12]
                    .into_iter()
                    .enumerate()
                    .any(|(index, height)| {
                        let center = 0.5 + (index as f32 - 2.0) * 0.116;
                        (x - center).abs() <= 0.027_f32.max(0.51 / size as f32)
                            && dy <= height * 0.5
                    });
            let rgb = if segment {
                [11, 15, 22]
            } else {
                [255, 190, 122]
            };
            pixels.extend(rgb);
            pixels.push((alpha * 255.0).round() as u8);
        }
    }
    pixels
}
