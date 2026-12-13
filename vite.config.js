import { defineConfig } from 'vite';
import fs from 'node:fs';
import path from 'node:path';
import crypto from 'node:crypto';

function swPrecachePlugin() {
  let outDir = 'dist';

  return {
    name: 'tap-color-sw-precache',
    apply: 'build',
    configResolved(config) {
      outDir = config.build.outDir || 'dist';
    },
    closeBundle() {
      const distPath = path.resolve(process.cwd(), outDir);
      const swPath = path.join(distPath, 'sw.js');
      if (!fs.existsSync(swPath)) return;

      const precacheUrls = new Set([
        '/',
        '/index.html',
        '/manifest.webmanifest',
        '/icons/icon-192.png',
        '/icons/icon-512.png',
      ]);

      const filesToHash = [];
      const indexPath = path.join(distPath, 'index.html');
      if (fs.existsSync(indexPath)) filesToHash.push(indexPath);

      // Top-level Vite hashed bundles & fonts inside dist/assets/ only (not converted/ thumbnails)
      const assetsDir = path.join(distPath, 'assets');
      if (fs.existsSync(assetsDir)) {
        for (const entry of fs.readdirSync(assetsDir, { withFileTypes: true })) {
          if (!entry.isFile()) continue;
          if (/\.(js|css|woff2?|svg)$/i.test(entry.name)) {
            precacheUrls.add(`/assets/${entry.name}`);
            filesToHash.push(path.join(assetsDir, entry.name));
          }
        }
      }

      // Rust WASM module & JS glue in dist/pkg/
      const pkgDir = path.join(distPath, 'pkg');
      if (fs.existsSync(pkgDir)) {
        for (const entry of fs.readdirSync(pkgDir, { withFileTypes: true })) {
          if (!entry.isFile()) continue;
          if (/\.(js|wasm)$/i.test(entry.name)) {
            precacheUrls.add(`/pkg/${entry.name}`);
            filesToHash.push(path.join(pkgDir, entry.name));
          }
        }
      }

      const sortedUrls = Array.from(precacheUrls).sort();
      const hash = crypto.createHash('sha256');
      hash.update(sortedUrls.join('\n'));
      for (const file of filesToHash.sort()) {
        hash.update(fs.readFileSync(file));
      }
      const buildVersion = hash.digest('hex').slice(0, 12);

      let cdnOrigin = '';
      if (process.env.VITE_ASSETS_CDN_URL) {
        try {
          cdnOrigin = new URL(process.env.VITE_ASSETS_CDN_URL).origin;
        } catch (_) {
          cdnOrigin = '';
        }
      }

      let swCode = fs.readFileSync(swPath, 'utf8');
      swCode = swCode
        .replace("'__SW_BUILD_VERSION__'", JSON.stringify(buildVersion))
        .replace('__SW_PRECACHE_URLS__', JSON.stringify(sortedUrls, null, 2))
        .replace("'__SW_ASSETS_CDN_ORIGIN__'", JSON.stringify(cdnOrigin));

      fs.writeFileSync(swPath, swCode, 'utf8');
      console.log(`[sw] Stamped dist/sw.js (version ${buildVersion}, ${sortedUrls.length} precache entries)`);
    },
  };
}

export default defineConfig({
  plugins: [swPrecachePlugin()],
  server: {
    port: 5173,
    host: true,
    allowedHosts: true,
    open: false
  }
});
