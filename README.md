# <img src="assets/logo.png" width="24"> img-ab

Fast desktop image A/B comparison tool. A native rewrite of img-ab in Rust (egui + wgpu).

## Starting a comparison

- **Drag and drop** images or folders onto the window or onto `img-ab.exe`.
- **Send To:** press Win+R, run `shell:sendto`, and put a shortcut to `img-ab.exe` there. Then select files or folders and choose Send To > img-ab. A second launch hands its files to the window that's already open.
- **Command line:** `img-ab.exe image1.png image2.png ...` or `img-ab.exe folderA folderB ...`
- **Ctrl+O / Ctrl+Shift+O** open images or folders.

What you drop decides what is compared:

| Dropped | Sources | Comparisons |
| --- | --- | --- |
| Images | each image | one |
| Several folders | each folder | files with the **same name** in each folder (or the **Nth file** of each folder; press `M` to switch) |
| One folder of slow.pics images | each source name in the file names | one per frame (shared file-name prefix) |
| One folder | the folder | one per image |

When a folder has no image for a comparison, that source shows as **missing**. The other images stay where they are; nothing shifts.

The navigator at the bottom shows where you are:
- which comparison you're on, plus a slider to scrub through them
- each source with its position in its folder (e.g. `37/118`) or `missing`
- which source is A and which is B

When matching by position and the file names differ, the navigator shows a warning. `L` opens a list of every comparison with a filter box and a dot for each source that has an image. Folders are watched, so images that appear or change (an upscaler still running, say) show up on their own.

Images are scaled to the tallest image's height, so a 1× source lines up with a 4× output. 100% zoom means one image pixel per physical screen pixel.

## Keys

Press `H` in the app for this list.

| Key | Action |
| --- | --- |
| `H` | Show/hide help |
| `1-9` | Select image (overlay) / left image A (slider) |
| `Ctrl+1-9` | Select right image B |
| Left / Right | Previous / next image A (Shift: image B) |
| Space (hold) | Show image B while held |
| Up / Down, PgUp / PgDn | Previous / next comparison |
| Home / End | First / last comparison |
| `L` | Comparison list |
| `M` | Change how folders are matched |
| `I` | Show/hide info and navigator |
| `A` | Toggle overlay / slider mode |
| `X` | Difference mode, \|A − B\| (`[` `]` change the gain) |
| `G` | Grid mode: all images side by side |
| `Q` | Zoom 100% |
| `W` / `E` | Zoom out / in |
| Mouse wheel | Zoom at cursor |
| Drag | Pan |
| Double-click | Toggle 100% / fit to window |
| `R` / `T` / `Z` | Fit to width / height / window |
| `Y` | Nearest neighbor / smooth sampling |
| `K` | Checkerboard behind transparency |
| Shift (hold) | Freeze the slider |
| `S` | Capture the view of every image |
| `Shift+S` | Export every image at full canvas size |
| `D` / `Shift+D` | Copy all images / image A to the copies folder |
| `Ctrl+C` | Copy image A to the clipboard |
| `F5` | Re-read folders from disk |
| Delete | Remove source A |
| `F` / F11 | Toggle fullscreen |
| `C` | Clear comparison |
| Esc | Close help or menu, else exit |

Captures go to `Pictures/img-ab/captures` and copies to `Pictures/img-ab/copies/<folder>`.

## Formats

PNG (8/16-bit), JPEG, WebP, GIF (first frame), BMP, TIFF, TGA, QOI, EXR, HDR, DDS, ICO, PNM, and JPEG XL. Pixels are shown as stored, with no color management. The readout at the bottom shows the value under the cursor at the file's own precision.

## Build

With Rust 1.100 or newer:

```
cargo build --release
```

`cargo run --release --example make_testset -- <dir>` writes a synthetic test set: several folders with gaps, a 4× upscale, gray, 16-bit, alpha, a corrupt file, and a slow.pics-style folder.
