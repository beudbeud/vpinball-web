use super::layout::StoredFormat;
use super::shrink::{
    Picture, Pixels, pack_shared_exponent, shrunk_size, unpack_shared_exponent as unpack,
};
use super::smaller::{halve_light, halve_painted};
use super::*;

fn encode(image: image::DynamicImage, format: image::ImageFormat) -> Vec<u8> {
    let mut bytes = std::io::Cursor::new(Vec::new());
    image.write_to(&mut bytes, format).unwrap();
    bytes.into_inner()
}

fn store(name: &str, disk_budget: u64) -> PictureStore {
    let folder = std::env::temp_dir().join(format!("vpw-pictures-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).unwrap();
    PictureStore {
        folder,
        largest_side: 8,
        layout: PictureLayout::default(),
        memory_budget: 1 << 20,
        disk_budget,
    }
}

fn picture(name: &str, encoded: Vec<u8>) -> Image {
    Image {
        name: name.into(),
        encoded: Some(encoded),
        rgba: None,
        width: 16,
        height: 8,
        has_alpha: true,
        alpha_test: -1.0,
        redrawn: false,
    }
}

#[test]
fn shared_exponent_packing_keeps_colours_within_its_precision() {
    for color in [
        [0.0, 0.0, 0.0],
        [1.0, 0.5, 0.25],
        [0.001, 0.0005, 0.0],
        [0.9999, 0.2, 0.1],
        [65408.0, 12.0, 300.0],
    ] {
        let brightest = color.iter().copied().fold(0.0, f32::max);
        for (packed, wanted) in unpack(pack_shared_exponent(color)).iter().zip(color) {
            assert!((packed - wanted).abs() <= brightest / 256.0, "{color:?}");
        }
    }
}

#[test]
fn pictures_shrink_in_proportion_and_never_grow() {
    assert_eq!(shrunk_size(8192, 4096, 2048), (2048, 1024));
    assert_eq!(shrunk_size(704, 8192, 2048), (176, 2048));
    assert_eq!(shrunk_size(100, 50, 2048), (100, 50));
    assert_eq!(shrunk_size(1024, 2371, 2048), (1024, 2371));
    assert_eq!(shrunk_size(2048, 3000, 2048), (1398, 2048));
}

#[test]
fn light_maps_are_averaged_in_linear_light() {
    // Alternating columns of 0 and 4 average to 2.
    let map = image::Rgb32FImage::from_fn(16, 8, |x, _| image::Rgb([(x % 2) as f32 * 4.0; 3]));
    let store = store("average", u64::MAX);
    let image = picture("map", encode(map.into(), image::ImageFormat::OpenExr));
    let prepared = store
        .prepare_one(&image, 0, &MemoryBudget::new(1))
        .expect("a stored light map");
    assert!(!prepared.translucent);
    let stored = file::read(&prepared.path).unwrap();
    assert_eq!((stored.width, stored.height), (8, 4));
    assert_eq!(stored.format, StoredFormat::SharedExponent);
    let texels = stored.bytes.as_chunks::<4>().0;
    assert!(
        texels
            .iter()
            .all(|t| unpack(u32::from_le_bytes(*t)) == [2.0; 3])
    );
    std::fs::remove_dir_all(store.folder).unwrap();
}

#[test]
fn transparency_is_remembered_and_damaged_files_are_replaced() {
    let store = store("alpha", u64::MAX);
    let budget = MemoryBudget::new(1 << 20);
    let clear = image::RgbaImage::from_pixel(16, 8, image::Rgba([9, 8, 7, 100]));
    let image = picture("glass", encode(clear.into(), image::ImageFormat::Png));
    let first = store.prepare_one(&image, 0, &budget).unwrap();
    assert!(first.translucent);
    std::fs::write(&first.path, b"damaged").unwrap();
    let second = store.prepare_one(&image, 0, &budget).unwrap();
    let stored = file::read(&second.path).unwrap();
    assert_eq!(stored.format, StoredFormat::Rgba8);
    assert_eq!(stored.bytes[..4], [9, 8, 7, 100]);
    assert!(
        store
            .prepare_one(&picture("bad", b"not a picture".to_vec()), 1, &budget)
            .is_none()
    );
    std::fs::remove_dir_all(store.folder).unwrap();
}

#[test]
fn the_oldest_unused_pictures_leave_a_full_folder() {
    let store = store("tidy", 10);
    let paths: Vec<PathBuf> = ["old", "kept", "new"]
        .iter()
        .enumerate()
        .map(|(age, name)| {
            let path = store.folder.join(name).with_extension(FILE_EXTENSION);
            std::fs::write(&path, [0; 5]).unwrap();
            let time = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(age as u64);
            File::open(&path).unwrap().set_modified(time).unwrap();
            path
        })
        .collect();
    store
        .forget_oldest(&HashSet::from([paths[0].clone()]))
        .unwrap();
    let left: Vec<bool> = paths.iter().map(|path| path.exists()).collect();
    assert_eq!(left, [true, false, true]);
    std::fs::remove_dir_all(store.folder).unwrap();
}

#[test]
fn smaller_copies_average_light_and_ignore_the_color_of_clear_texels() {
    let red = [255, 0, 0, 255];
    let clear_green = [0, 255, 0, 0];
    let painted = [red, clear_green, red, clear_green].concat();
    assert_eq!(halve_painted(&painted, (2, 2)), [255, 0, 0, 128]);
    // Half the light of white is a byte of 188, not of 128.
    let checkers = [[255; 4], [0, 0, 0, 255], [0, 0, 0, 255], [255; 4]].concat();
    assert_eq!(halve_painted(&checkers, (2, 2)), [188, 188, 188, 255]);
    let light = [0.0, 8.0].map(|value| pack_shared_exponent([value; 3]));
    assert_eq!(
        halve_light(&light, (2, 1)),
        [pack_shared_exponent([4.0; 3])]
    );
}

#[test]
fn compressed_pictures_keep_their_colors_on_every_level() {
    // Two flat halves, which every block format holds almost exactly.
    let (width, height) = (24, 12);
    let rgba: Vec<u8> = (0..width * height)
        .flat_map(|i| {
            if i % width < width / 2 {
                [200, 40, 90, 255]
            } else {
                [20, 160, 60, 128]
            }
        })
        .collect();
    for (formats, translucent) in [
        (BlockFormats::Bc, false),
        (BlockFormats::Bc, true),
        (BlockFormats::Etc2, false),
        (BlockFormats::Etc2, true),
    ] {
        let stored = StoredPicture::new(
            Picture {
                width,
                height,
                pixels: Pixels::Standard(rgba.clone()),
                translucent,
            },
            PictureLayout {
                compression: Some(formats),
                smaller_copies: true,
            },
        );
        assert_eq!(stored.levels, 5);
        let size = (width, height);
        assert_eq!(
            stored.bytes.len() as u64,
            stored.format.bytes(size, stored.levels)
        );
        let decoded = match stored.format {
            StoredFormat::Bc1 => decode_bc1(&stored.bytes, size),
            StoredFormat::Bc3 => ctt_etcpak::decode::decode_bc3(&stored.bytes, width, height),
            StoredFormat::Etc2Rgb => ctt_etcpak::decode::decode_rgb(&stored.bytes, width, height),
            StoredFormat::Etc2Rgba => ctt_etcpak::decode::decode_rgba(&stored.bytes, width, height),
            other => panic!("{other:?} is not compressed"),
        };
        for (got, wanted) in decoded
            .as_chunks::<4>()
            .0
            .iter()
            .zip(rgba.as_chunks::<4>().0)
        {
            let channels = if translucent { 4 } else { 3 };
            for channel in 0..channels {
                let error = got[channel].abs_diff(wanted[channel]);
                assert!(error <= 8, "{:?}: {got:?} for {wanted:?}", stored.format);
            }
        }
    }
}

/// The library's own BC1 decoder leaves rows out. A BC3 block is the same one
/// after eight bytes of alpha.
fn decode_bc1(blocks: &[u8], (width, height): (u32, u32)) -> Vec<u8> {
    let opaque = [255, 255, 0, 0, 0, 0, 0, 0];
    let with_alpha: Vec<u8> = blocks
        .as_chunks::<8>()
        .0
        .iter()
        .flat_map(|block| [opaque, *block].concat())
        .collect();
    ctt_etcpak::decode::decode_bc3(&with_alpha, width, height)
}

#[test]
fn a_shrunk_picture_fills_whole_blocks_and_a_small_odd_one_stays_as_it_is() {
    let mut store = store("blocks", u64::MAX);
    store.largest_side = 30;
    store.layout.compression = Some(BlockFormats::Etc2);
    let budget = MemoryBudget::new(1 << 20);
    for (size, stored_size, format) in [
        ((64, 32), (28, 12), StoredFormat::Etc2Rgb),
        ((7, 5), (7, 5), StoredFormat::Rgba8),
    ] {
        let plain = image::RgbaImage::from_pixel(size.0, size.1, image::Rgba([9, 8, 7, 255]));
        let image = picture("plain", encode(plain.into(), image::ImageFormat::Png));
        let prepared = store.prepare_one(&image, 0, &budget).unwrap();
        let stored = file::read(&prepared.path).unwrap();
        assert_eq!((stored.width, stored.height), stored_size);
        assert_eq!(stored.format, format);
    }
    std::fs::remove_dir_all(store.folder).unwrap();
}
