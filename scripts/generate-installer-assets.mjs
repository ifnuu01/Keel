#!/usr/bin/env node
/**
 * Deterministic 24-bit uncompressed Windows BMP generator for Keel NSIS & WiX installers.
 *
 * Outputs exact dimensions required by Tauri v2 Windows bundlers:
 * - src-tauri/icons/installer-sidebar.bmp (164 x 314, 24-bit BMP — NSIS welcome/finish)
 * - src-tauri/icons/installer-header.bmp  (150 x 57,  24-bit BMP — NSIS page header)
 * - src-tauri/icons/wix-banner.bmp        (493 x 58,  24-bit BMP — WiX MSI top banner)
 * - src-tauri/icons/wix-dialog.bmp        (493 x 312, 24-bit BMP — WiX MSI welcome/finish)
 *
 * Zero external npm dependencies; uses 4x4 supersampled anti-aliasing for crisp
 * rendering of the 3-facet Keel BrandMark on #13151a / #1e2128 surfaces.
 */

import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const ROOT_DIR = path.resolve(__dirname, '..');
const ICONS_DIR = path.join(ROOT_DIR, 'src-tauri', 'icons');

/** Approved 3-facet solid Keel BrandMark polygons in 24x24 viewBox space */
const BRAND_FACETS = [
	// Top diamond
	[
		[12, 3.2],
		[17.8, 6.4],
		[12, 9.6],
		[6.2, 6.4]
	],
	// Left keel hull facet
	[
		[3, 8.6],
		[10.9, 13],
		[10.9, 20.8],
		[5.1, 14.5]
	],
	// Right keel hull facet
	[
		[21, 8.6],
		[13.1, 13],
		[13.1, 20.8],
		[18.9, 14.5]
	]
];

/** Minimal crisp 5x7 bitmap glyphs for "KEEL" wordmark */
const WORDMARK_KEEL = {
	K: ['10001', '10010', '10100', '11000', '10100', '10010', '10001'],
	E: ['11111', '10000', '10000', '11110', '10000', '10000', '11111'],
	L: ['10000', '10000', '10000', '10000', '10000', '10000', '11111']
};

/** Palette aligned with Keel Dark Soft Charcoal & Light Herd Glass */
const PALETTE = {
	sidebarBg: [0x13, 0x15, 0x1a], // #13151a
	surface: [0x1e, 0x21, 0x28], // #1e2128
	surfaceSubtle: [0x18, 0x1b, 0x21], // #181b21
	borderDark: [0x2a, 0x30, 0x3c], // #2a303c
	brandMark: [0xe6, 0xe9, 0xf0], // #e6e9f0
	brandFacetDim: [0xc8, 0xd0, 0xde], // subtle depth on side facets
	accentBlue: [0x60, 0xa5, 0xfa], // #60a5fa
	mutedText: [0x8c, 0x95, 0xa6], // #8c95a6
	lightCanvas: [0xf3, 0xf5, 0xf8], // #f3f5f8
	lightSurface: [0xff, 0xff, 0xff], // #ffffff
	lightDivider: [0xe2, 0xe8, 0xf0] // #e2e8f0
};

function pointInPolygon(px, py, polygon) {
	let inside = false;
	for (let i = 0, j = polygon.length - 1; i < polygon.length; j = i++) {
		const [xi, yi] = polygon[i];
		const [xj, yj] = polygon[j];
		const intersect = yi > py !== yj > py && px < ((xj - xi) * (py - yi)) / (yj - yi) + xi;
		if (intersect) inside = !inside;
	}
	return inside;
}

function mixColor(bg, fg, alpha) {
	const inv = 1 - alpha;
	return [
		Math.round(bg[0] * inv + fg[0] * alpha),
		Math.round(bg[1] * inv + fg[1] * alpha),
		Math.round(bg[2] * inv + fg[2] * alpha)
	];
}

function createCanvas(width, height, bg) {
	const buf = new Uint8Array(width * height * 3);
	for (let i = 0; i < width * height; i++) {
		const idx = i * 3;
		buf[idx] = bg[0];
		buf[idx + 1] = bg[1];
		buf[idx + 2] = bg[2];
	}
	return { width, height, buf };
}

function setPixel(canvas, x, y, rgb) {
	if (x < 0 || y < 0 || x >= canvas.width || y >= canvas.height) return;
	const idx = (y * canvas.width + x) * 3;
	canvas.buf[idx] = rgb[0];
	canvas.buf[idx + 1] = rgb[1];
	canvas.buf[idx + 2] = rgb[2];
}

function getPixel(canvas, x, y) {
	const cx = Math.max(0, Math.min(canvas.width - 1, x));
	const cy = Math.max(0, Math.min(canvas.height - 1, y));
	const idx = (cy * canvas.width + cx) * 3;
	return [canvas.buf[idx], canvas.buf[idx + 1], canvas.buf[idx + 2]];
}

function fillRect(canvas, x, y, w, h, rgb, alpha = 1) {
	const x0 = Math.max(0, Math.floor(x));
	const y0 = Math.max(0, Math.floor(y));
	const x1 = Math.min(canvas.width, Math.ceil(x + w));
	const y1 = Math.min(canvas.height, Math.ceil(y + h));
	for (let py = y0; py < y1; py++) {
		for (let px = x0; px < x1; px++) {
			if (alpha >= 1) {
				setPixel(canvas, px, py, rgb);
			} else {
				setPixel(canvas, px, py, mixColor(getPixel(canvas, px, py), rgb, alpha));
			}
		}
	}
}

function fillRoundedRect(canvas, x, y, w, h, radius, rgb, alpha = 1) {
	const x0 = Math.max(0, Math.floor(x));
	const y0 = Math.max(0, Math.floor(y));
	const x1 = Math.min(canvas.width, Math.ceil(x + w));
	const y1 = Math.min(canvas.height, Math.ceil(y + h));
	const r = Math.max(0, radius);

	for (let py = y0; py < y1; py++) {
		for (let px = x0; px < x1; px++) {
			let hits = 0;
			const sub = 4;
			for (let sy = 0; sy < sub; sy++) {
				for (let sx = 0; sx < sub; sx++) {
					const u = px + (sx + 0.5) / sub;
					const v = py + (sy + 0.5) / sub;
					if (u < x || u > x + w || v < y || v > y + h) continue;
					const dx = u < x + r ? x + r - u : u > x + w - r ? u - (x + w - r) : 0;
					const dy = v < y + r ? y + r - v : v > y + h - r ? v - (y + h - r) : 0;
					if (dx * dx + dy * dy <= r * r) hits++;
				}
			}
			if (hits > 0) {
				const cov = (hits / (sub * sub)) * alpha;
				setPixel(canvas, px, py, mixColor(getPixel(canvas, px, py), rgb, cov));
			}
		}
	}
}

function drawRoundedCard(canvas, x, y, w, h, radius, fillRgb, borderRgb) {
	fillRoundedRect(canvas, x, y, w, h, radius, borderRgb, 1);
	fillRoundedRect(canvas, x + 1, y + 1, w - 2, h - 2, Math.max(0, radius - 1), fillRgb, 1);
}

/** Draw anti-aliased 3-facet Keel BrandMark inside box (x, y, size, size) */
function drawBrandMark(canvas, x, y, size, topColor = PALETTE.brandMark, sideColor = PALETTE.brandFacetDim) {
	const sub = 4;
	const x0 = Math.max(0, Math.floor(x));
	const y0 = Math.max(0, Math.floor(y));
	const x1 = Math.min(canvas.width, Math.ceil(x + size));
	const y1 = Math.min(canvas.height, Math.ceil(y + size));

	for (let py = y0; py < y1; py++) {
		for (let px = x0; px < x1; px++) {
			let topHits = 0;
			let sideHits = 0;
			for (let sy = 0; sy < sub; sy++) {
				for (let sx = 0; sx < sub; sx++) {
					const vx = ((px + (sx + 0.5) / sub - x) / size) * 24;
					const vy = ((py + (sy + 0.5) / sub - y) / size) * 24;
					if (pointInPolygon(vx, vy, BRAND_FACETS[0])) {
						topHits++;
					} else if (pointInPolygon(vx, vy, BRAND_FACETS[1]) || pointInPolygon(vx, vy, BRAND_FACETS[2])) {
						sideHits++;
					}
				}
			}
			const total = topHits + sideHits;
			if (total > 0) {
				const samples = sub * sub;
				const fg =
					topHits >= sideHits
						? mixColor(sideColor, topColor, topHits / total)
						: mixColor(topColor, sideColor, sideHits / total);
				const cov = total / samples;
				setPixel(canvas, px, py, mixColor(getPixel(canvas, px, py), fg, cov));
			}
		}
	}
}

/** Draw crisp pixel-aligned "KEEL" geometric wordmark */
function drawWordmarkKeel(canvas, startX, startY, scale, gap, rgb) {
	const letters = ['K', 'E', 'E', 'L'];
	let cursorX = startX;
	for (const ch of letters) {
		const rows = WORDMARK_KEEL[ch];
		for (let r = 0; r < rows.length; r++) {
			for (let c = 0; c < rows[r].length; c++) {
				if (rows[r][c] === '1') {
					fillRect(canvas, cursorX + c * scale, startY + r * scale, scale, scale, rgb, 1);
				}
			}
		}
		cursorX += 5 * scale + gap;
	}
}

/** Encode RGB canvas into uncompressed 24-bit Windows BMP (bottom-up rows, 4-byte padded) */
function encodeBmp24(canvas) {
	const { width, height, buf } = canvas;
	const rowBytes = width * 3;
	const rowStride = (rowBytes + 3) & ~3;
	const pixelArraySize = rowStride * height;
	const headerSize = 54;
	const fileSize = headerSize + pixelArraySize;
	const out = Buffer.alloc(fileSize);

	// BITMAPFILEHEADER (14 bytes)
	out.write('BM', 0, 2, 'ascii');
	out.writeUInt32LE(fileSize, 2);
	out.writeUInt16LE(0, 6);
	out.writeUInt16LE(0, 8);
	out.writeUInt32LE(headerSize, 10);

	// BITMAPINFOHEADER (40 bytes)
	out.writeUInt32LE(40, 14);
	out.writeInt32LE(width, 18);
	out.writeInt32LE(height, 22); // positive = bottom-up
	out.writeUInt16LE(1, 26); // planes
	out.writeUInt16LE(24, 28); // 24-bit RGB
	out.writeUInt32LE(0, 30); // BI_RGB (uncompressed)
	out.writeUInt32LE(pixelArraySize, 34);
	out.writeInt32LE(2835, 38); // 72 DPI
	out.writeInt32LE(2835, 42);
	out.writeUInt32LE(0, 46);
	out.writeUInt32LE(0, 50);

	for (let y = 0; y < height; y++) {
		const srcRow = height - 1 - y; // BMP stores rows bottom-up
		const dstOffset = headerSize + y * rowStride;
		for (let x = 0; x < width; x++) {
			const srcIdx = (srcRow * width + x) * 3;
			const dstIdx = dstOffset + x * 3;
			// BMP pixel order is BGR
			out[dstIdx] = buf[srcIdx + 2];
			out[dstIdx + 1] = buf[srcIdx + 1];
			out[dstIdx + 2] = buf[srcIdx];
		}
	}

	return out;
}

function buildSidebarPanel(width, height) {
	const canvas = createCanvas(width, height, PALETTE.sidebarBg);

	// Subtle vertical surface elevation gradient on left panel
	for (let y = 0; y < height; y++) {
		const t = Math.max(0, 1 - y / (height * 0.65));
		fillRect(canvas, 0, y, width, 1, PALETTE.surface, t * 0.35);
	}

	// Top subtle blue glow behind emblem
	const cx = Math.floor(width / 2);
	const cy = Math.floor(height * 0.38);
	for (let py = Math.max(0, cy - 64); py < Math.min(height, cy + 64); py++) {
		for (let px = Math.max(0, cx - 64); px < Math.min(width, cx + 64); px++) {
			const dist = Math.hypot(px - cx, py - cy);
			if (dist < 64) {
				const glow = Math.pow(1 - dist / 64, 2) * 0.14;
				setPixel(canvas, px, py, mixColor(getPixel(canvas, px, py), PALETTE.accentBlue, glow));
			}
		}
	}

	// Centered Keel emblem card
	const cardSize = 84;
	const cardX = Math.round((width - cardSize) / 2);
	const cardY = Math.round(height * 0.25);
	drawRoundedCard(canvas, cardX, cardY, cardSize, cardSize, 16, PALETTE.surface, PALETTE.borderDark);
	drawBrandMark(canvas, cardX + 16, cardY + 16, 52, PALETTE.brandMark, PALETTE.brandFacetDim);

	// Wordmark "KEEL" centered under card
	const wmScale = 3;
	const wmGap = 5;
	const wmWidth = 4 * (5 * wmScale) + 3 * wmGap; // 4*15 + 15 = 75
	const wmX = Math.round((width - wmWidth) / 2);
	const wmY = cardY + cardSize + 22;
	drawWordmarkKeel(canvas, wmX, wmY, wmScale, wmGap, PALETTE.brandMark);

	// Minimal accent bar under wordmark
	fillRoundedRect(canvas, Math.round((width - 44) / 2), wmY + 31, 44, 3, 1.5, PALETTE.accentBlue, 0.85);

	// Bottom subtle divider bar
	fillRect(canvas, 20, height - 34, width - 40, 1, PALETTE.borderDark, 0.8);
	fillRoundedRect(canvas, 20, height - 22, 24, 4, 2, PALETTE.accentBlue, 0.7);
	fillRoundedRect(canvas, 48, height - 22, 46, 4, 2, PALETTE.borderDark, 1);

	// Right 1px divider
	fillRect(canvas, width - 1, 0, 1, height, PALETTE.borderDark, 1);

	return canvas;
}

function buildNsisHeader() {
	// 150 x 57 — dark charcoal branded header badge for NSIS interior pages
	const width = 150;
	const height = 57;
	const canvas = createCanvas(width, height, PALETTE.sidebarBg);

	drawRoundedCard(canvas, 4, 4, width - 8, height - 8, 8, PALETTE.surface, PALETTE.borderDark);
	drawBrandMark(canvas, 14, 13, 31, PALETTE.brandMark, PALETTE.brandFacetDim);
	drawWordmarkKeel(canvas, 56, 21, 2, 4, PALETTE.brandMark);
	fillRoundedRect(canvas, 56, 39, 32, 2, 1, PALETTE.accentBlue, 0.9);

	return canvas;
}

function buildWixBanner() {
	// 493 x 58 — WiX draws black title text on left (x: 15..380), so keep left light & readable,
	// and place dark charcoal Keel brand badge on right (x: 382..493).
	const width = 493;
	const height = 58;
	const canvas = createCanvas(width, height, PALETTE.lightSurface);

	// Subtle light herd glass top strip & bottom hairline divider
	fillRect(canvas, 0, 0, width, height - 1, PALETTE.lightSurface, 1);
	fillRect(canvas, 0, height - 1, width, 1, PALETTE.lightDivider, 1);

	// Right-aligned Keel dark charcoal brand badge
	const badgeW = 110;
	const badgeX = width - badgeW - 8;
	drawRoundedCard(canvas, badgeX, 6, badgeW, height - 12, 8, PALETTE.sidebarBg, PALETTE.borderDark);
	drawBrandMark(canvas, badgeX + 11, 14, 30, PALETTE.brandMark, PALETTE.brandFacetDim);
	drawWordmarkKeel(canvas, badgeX + 48, 22, 2, 3, PALETTE.brandMark);

	return canvas;
}

function buildWixDialog() {
	// 493 x 312 — Left 164px is Keel dark charcoal sidebar; right 329px is clean white for WiX text contrast.
	const width = 493;
	const height = 312;
	const leftW = 164;

	const leftPanel = buildSidebarPanel(leftW, height);
	const canvas = createCanvas(width, height, PALETTE.lightSurface);

	// Copy left panel
	for (let y = 0; y < height; y++) {
		for (let x = 0; x < leftW; x++) {
			setPixel(canvas, x, y, getPixel(leftPanel, x, y));
		}
	}

	// Subtle light top hairline accent on right pane
	fillRect(canvas, leftW, 0, width - leftW, 3, PALETTE.lightCanvas, 1);

	return canvas;
}

function main() {
	fs.mkdirSync(ICONS_DIR, { recursive: true });

	const specs = [
		{ name: 'installer-sidebar.bmp', canvas: buildSidebarPanel(164, 314) },
		{ name: 'installer-header.bmp', canvas: buildNsisHeader() },
		{ name: 'wix-banner.bmp', canvas: buildWixBanner() },
		{ name: 'wix-dialog.bmp', canvas: buildWixDialog() }
	];

	for (const spec of specs) {
		const outPath = path.join(ICONS_DIR, spec.name);
		const bmp = encodeBmp24(spec.canvas);
		fs.writeFileSync(outPath, bmp);
		console.log(
			`Generated ${path.relative(ROOT_DIR, outPath)} (${spec.canvas.width}x${spec.canvas.height}, 24-bit BMP, ${bmp.length} bytes)`
		);
	}
}

main();
