/* Minimal zero-dependency QR Code SVG generator (ISO/IEC 18004, Byte Mode, ECC Level L, Versions 1-6)
 * Works 100% offline in pure LAN environments for URLs up to ~130 bytes.
 */
(function (global) {
  "use strict";

  const GF_EXP = new Uint8Array(512);
  const GF_LOG = new Uint8Array(256);
  (function initGF() {
    let x = 1;
    for (let i = 0; i < 255; i++) {
      GF_EXP[i] = x;
      GF_LOG[x] = i;
      x <<= 1;
      if (x & 0x100) x ^= 0x11d;
    }
    for (let i = 255; i < 512; i++) GF_EXP[i] = GF_EXP[i - 255];
  })();

  function gfMul(a, b) {
    if (a === 0 || b === 0) return 0;
    return GF_EXP[GF_LOG[a] + GF_LOG[b]];
  }

  function rsGeneratorPoly(degree) {
    let poly = [1];
    for (let i = 0; i < degree; i++) {
      const next = new Array(poly.length + 1).fill(0);
      const factor = GF_EXP[i];
      for (let j = 0; j < poly.length; j++) {
        next[j] ^= poly[j];
        next[j + 1] ^= gfMul(poly[j], factor);
      }
      poly = next;
    }
    return poly;
  }

  function rsEncode(data, ecCount) {
    const gen = rsGeneratorPoly(ecCount);
    const res = new Uint8Array(data.length + ecCount);
    res.set(data);
    for (let i = 0; i < data.length; i++) {
      const coef = res[i];
      if (coef !== 0) {
        for (let j = 1; j < gen.length; j++) {
          res[i + j] ^= gfMul(gen[j], coef);
        }
      }
    }
    return res.slice(data.length);
  }

  // Version specs for ECC Level L (single block for versions 1-5, 2 blocks for version 6)
  const VERSIONS = [
    null,
    { size: 21, dataCodewords: 19, ecPerBlock: 7, blocks: 1, align: [] },
    { size: 25, dataCodewords: 34, ecPerBlock: 10, blocks: 1, align: [6, 18] },
    { size: 29, dataCodewords: 55, ecPerBlock: 15, blocks: 1, align: [6, 22] },
    { size: 33, dataCodewords: 80, ecPerBlock: 20, blocks: 1, align: [6, 26] },
    { size: 37, dataCodewords: 108, ecPerBlock: 26, blocks: 1, align: [6, 30] },
    { size: 41, dataCodewords: 136, ecPerBlock: 18, blocks: 2, align: [6, 34] },
  ];

  function encodeData(bytes, ver) {
    const spec = VERSIONS[ver];
    const bits = [];
    const pushBits = (val, len) => {
      for (let i = len - 1; i >= 0; i--) bits.push((val >> i) & 1);
    };
    pushBits(0b0100, 4); // Byte mode
    pushBits(bytes.length, 8);
    for (let i = 0; i < bytes.length; i++) pushBits(bytes[i], 8);
    const maxBits = spec.dataCodewords * 8;
    const term = Math.min(4, maxBits - bits.length);
    for (let i = 0; i < term; i++) bits.push(0);
    while (bits.length % 8 !== 0) bits.push(0);

    const codewords = [];
    for (let i = 0; i < bits.length; i += 8) {
      let b = 0;
      for (let j = 0; j < 8; j++) b = (b << 1) | bits[i + j];
      codewords.push(b);
    }
    const pads = [0xec, 0x11];
    let p = 0;
    while (codewords.length < spec.dataCodewords) {
      codewords.push(pads[p++ & 1]);
    }

    const blockSize = spec.dataCodewords / spec.blocks;
    const dataBlocks = [];
    const ecBlocks = [];
    for (let b = 0; b < spec.blocks; b++) {
      const slice = codewords.slice(b * blockSize, (b + 1) * blockSize);
      dataBlocks.push(slice);
      ecBlocks.push(rsEncode(slice, spec.ecPerBlock));
    }

    const finalBytes = [];
    for (let i = 0; i < blockSize; i++) {
      for (let b = 0; b < spec.blocks; b++) finalBytes.push(dataBlocks[b][i]);
    }
    for (let i = 0; i < spec.ecPerBlock; i++) {
      for (let b = 0; b < spec.blocks; b++) finalBytes.push(ecBlocks[b][i]);
    }
    return finalBytes;
  }

  function buildMatrix(text) {
    const bytes = new TextEncoder().encode(text);
    let ver = 1;
    while (ver < VERSIONS.length && bytes.length + 2 > VERSIONS[ver].dataCodewords) ver++;
    if (ver >= VERSIONS.length) return null;

    const spec = VERSIONS[ver];
    const size = spec.size;
    const mat = Array.from({ length: size }, () => new Int8Array(size)); // 0 empty, 1 dark, -1 light
    const isFunc = Array.from({ length: size }, () => new Uint8Array(size));

    const setFunc = (r, c, dark) => {
      if (r >= 0 && r < size && c >= 0 && c < size) {
        mat[r][c] = dark ? 1 : -1;
        isFunc[r][c] = 1;
      }
    };

    const drawFinder = (r0, c0) => {
      for (let dr = -1; dr <= 7; dr++) {
        for (let dc = -1; dc <= 7; dc++) {
          const r = r0 + dr, c = c0 + dc;
          if (r < 0 || r >= size || c < 0 || c >= size) continue;
          const inBox = dr >= 0 && dr <= 6 && dc >= 0 && dc <= 6;
          const border = dr === 0 || dr === 6 || dc === 0 || dc === 6;
          const center = dr >= 2 && dr <= 4 && dc >= 2 && dc <= 4;
          setFunc(r, c, inBox && (border || center));
        }
      }
    };

    drawFinder(0, 0);
    drawFinder(0, size - 7);
    drawFinder(size - 7, 0);

    // Timing patterns
    for (let i = 8; i < size - 8; i++) {
      setFunc(6, i, i % 2 === 0);
      setFunc(i, 6, i % 2 === 0);
    }

    // Alignment patterns
    for (const r of spec.align) {
      for (const c of spec.align) {
        if (isFunc[r][c]) continue;
        for (let dr = -2; dr <= 2; dr++) {
          for (let dc = -2; dc <= 2; dc++) {
            const dist = Math.max(Math.abs(dr), Math.abs(dc));
            setFunc(r + dr, c + dc, dist !== 1);
          }
        }
      }
    }

    // Reserve format info + dark module
    for (let i = 0; i < 9; i++) {
      if (!isFunc[8][i]) setFunc(8, i, false);
      if (!isFunc[i][8]) setFunc(i, 8, false);
    }
    for (let i = 0; i < 8; i++) {
      setFunc(8, size - 1 - i, false);
      setFunc(size - 1 - i, 8, false);
    }
    setFunc(size - 8, 8, true);

    // Place data bits (mask 0: (r + c) % 2 === 0)
    const codewords = encodeData(bytes, ver);
    let bitIdx = 0;
    const totalBits = codewords.length * 8;
    for (let right = size - 1; right >= 1; right -= 2) {
      if (right === 6) right = 5;
      for (let vert = 0; vert < size; vert++) {
        const up = (((right + 1) & 2) === 0);
        const r = up ? size - 1 - vert : vert;
        for (let j = 0; j < 2; j++) {
          const c = right - j;
          if (isFunc[r][c]) continue;
          let dark = false;
          if (bitIdx < totalBits) {
            dark = ((codewords[bitIdx >> 3] >> (7 - (bitIdx & 7))) & 1) === 1;
            bitIdx++;
          }
          if ((r + c) % 2 === 0) dark = !dark; // Mask 0
          mat[r][c] = dark ? 1 : -1;
        }
      }
    }

    // Format bits for ECC Level L (01) + Mask 0 (000) -> 01000 -> BCH + XOR 0x5412 = 0x77C4
    const fmt = 0x77c4;
    for (let i = 0; i <= 5; i++) setFunc(8, i, ((fmt >> (14 - i)) & 1) === 1);
    setFunc(8, 7, ((fmt >> 8) & 1) === 1);
    setFunc(8, 8, ((fmt >> 7) & 1) === 1);
    setFunc(7, 8, ((fmt >> 6) & 1) === 1);
    for (let i = 9; i < 15; i++) setFunc(14 - i, 8, ((fmt >> (14 - i)) & 1) === 1);

    for (let i = 0; i < 8; i++) setFunc(8, size - 1 - i, ((fmt >> i) & 1) === 1);
    for (let i = 8; i < 15; i++) setFunc(size - 15 + i, 8, ((fmt >> i) & 1) === 1);

    return mat;
  }

  function toSVG(text) {
    const mat = buildMatrix(text);
    if (!mat) return "";
    const n = mat.length;
    const pad = 2;
    const total = n + pad * 2;
    let d = "";
    for (let r = 0; r < n; r++) {
      for (let c = 0; c < n; c++) {
        if (mat[r][c] === 1) {
          d += `M${c + pad},${r + pad}h1v1h-1z`;
        }
      }
    }
    return `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 ${total} ${total}" shape-rendering="crispEdges" role="img" aria-label="局域网访问二维码"><rect width="${total}" height="${total}" fill="#ffffff"/><path d="${d}" fill="#0F172A"/></svg>`;
  }

  global.LanQRCode = { toSVG };
})(window);
