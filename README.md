# 🎨 Tap Color • WebAssembly Art Studio

A relaxing, high-performance **Tap to Color** (Color-by-Number) game targeting the browser via **WebAssembly (WASM)** compiled from **Rust**, rendering directly to an HTML5 `<canvas>` using `web-sys` and `wasm-bindgen`.

---

## ⚡ Fedora Linux Setup Guide

To build and run this project in your Fedora environment, run the following steps in your terminal:

### 1. Install Fedora Development Tools
Install the standard C/C++ compiler and toolchain (needed for linker tooling and native utilities):
```bash
sudo dnf install -y gcc gcc-c++ make clang lld
```

### 2. Configure Rust & WebAssembly Target
Ensure Rust is in your current shell's `PATH` and install the `wasm32-unknown-unknown` compilation target:
```bash
# Load Rust environment into current shell
source "$HOME/.cargo/env"

# Add WebAssembly target
rustup target add wasm32-unknown-unknown
```

### 3. Install `wasm-pack`
`wasm-pack` manages building, optimizing, and generating JavaScript glue code for Rust WASM modules:
```bash
# Official installer script
curl https://rustwasm.github.io/wasm-pack/installer/init.sh -sSf | sh
```
*(Alternatively: `cargo install wasm-pack`)*

---

## 🚀 Building & Running the Project

From this folder (`/home/jmayer/Dev/Tap-Color`):

### 1. Compile the Rust WebAssembly Package
```bash
wasm-pack build --target web --out-dir public/pkg
```
This generates the optimized `.wasm` binary and JavaScript interop bindings in the `public/pkg/` directory.

### 2. Launch Local Web Server
You can launch using any of the following:

**Using Vite (Recommended for hot reload):**
```bash
npm install
npm run dev
```

**Or using Python:**
```bash
python3 -m http.server 8080
```

**Or using npx serve:**
```bash
npx serve .
```

Open your browser at `http://localhost:5173` (or `http://localhost:8080`).

---

## ☁️ Cloudflare R2 Assets & Deployment

Source artwork originals (`public/assets/paint_by_number` and `public/assets/diamond_art_only`) and optional CDN-hosted build assets can be synced with Cloudflare R2 using `scripts/r2_assets.py` (Python standard library only, no extra packages required).

### 1. Configure `.env`
Copy `.env.example` to `.env` and fill in your R2 credentials:
```bash
cp .env.example .env
```

Required for R2 sync (`ACCESS_KEY_ID` / `R2_ACCESS_KEY_ID`, `SECRET_ACCESS_KEY` / `R2_SECRET_ACCESS_KEY`, `ENDPOINT` / `R2_ENDPOINT`):
- `ACCESS_KEY_ID`
- `SECRET_ACCESS_KEY`
- `ENDPOINT`

Optional overrides:
- `R2_BUCKET` (default: `tj-color`)
- `R2_PREFIX` (default: `assets` — source artwork prefix)
- `R2_CDN_PREFIX` (default: `cdn/assets` — built `dist/assets` CDN prefix)
- `VITE_ASSETS_CDN_URL` (public R2/CDN base URL used by Vite when serving assets from CDN)

### 2. Sync Artwork with R2
```bash
npm run assets:pull       # Download source artwork originals from R2 to public/assets/
npm run assets:push       # Upload local source artwork originals to R2
npm run assets:push-dist  # Upload built dist/assets/ to the R2 CDN prefix
npm run assets:status     # Show local vs. R2 sync status
```

### 3. Build & Deploy to Cloudflare Pages
```bash
npm run build   # Converts artwork, compiles WASM, builds Vite bundle, shrinks dist thumbnails
npm run deploy  # Runs build and deploys dist/ via `npx wrangler pages deploy dist`
```
*(Requires Python 3 with `Pillow` or `PyGObject` + `PyCairo` for artwork conversion, and Wrangler authentication via `npx wrangler login` or Cloudflare API token env vars.)*

---

## 🌟 Game Features

- **Blazing Fast WebAssembly Engine**: Point-in-polygon raycasting, camera transformation matrices, particle animations, and canvas rendering written in pure Rust.
- **Multiple Hand-Crafted Artworks**:
  - *Origami Hummingbird & Blossoms*
  - *Cosmic Whale & Constellations*
  - *Stained Glass Monarch Butterfly*
  - *Geometric Sunset Mountains*
- **Procedural Stained Glass Generator**: Generate unlimited Voronoi stained-glass mosaics with custom color palettes (Sunset, Emerald, Neon Cyber).
- **Interactive Assistance Tools**:
  - **Hint Spotlight**: Locates hidden uncompleted pieces and smoothly pans/zooms the camera.
  - **Magic Wand (Fill Color)**: Instantly completes the active color group.
  - **Toggle Outlines**: Clean line-art switch to admire the artwork with or without border strokes.
- **Relaxing Audio Experience**: Built-in harmonic pentatonic synthesizer using the Web Audio API that dynamically plays pleasant notes as you color.
- **Mobile & Desktop Controls**: Smooth mouse drag pan, wheel zoom, single-touch tap, and multi-touch pinch-to-zoom.
- **Victory Screen & Export**: Confetti celebrations, completion stats (time, accuracy, total pieces), and high-resolution PNG image download.
