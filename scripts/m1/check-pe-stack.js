'use strict';
// Verifies a built Windows x64 PE executable (MSVC or GNU) cannot trigger
// STATUS_STACK_OVERFLOW (0xc00000fd) on launch:
//   1. PE OptionalHeader SizeOfStackReserve >= minReserveBytes (default 8 MiB)
//   2. No single function calls __chkstk / ___chkstk_ms with a frame > maxFrameBytes (default 512 KiB)

const fs = require('node:fs');
const path = require('node:path');

const DEFAULT_MIN_RESERVE_BYTES = 8 * 1024 * 1024;
const DEFAULT_MAX_FRAME_BYTES = 512 * 1024;

function parsePe64(buffer) {
  if (!Buffer.isBuffer(buffer) || buffer.length < 0x100) {
    throw new Error('PE_INVALID: file too small');
  }
  if (buffer[0] !== 0x4d || buffer[1] !== 0x5a) {
    throw new Error('PE_INVALID: missing MZ signature');
  }
  const peOff = buffer.readUInt32LE(0x3c);
  if (peOff + 24 + 96 > buffer.length) {
    throw new Error('PE_INVALID: PE header out of bounds');
  }
  if (buffer.readUInt32LE(peOff) !== 0x00004550) {
    throw new Error('PE_INVALID: missing PE00 signature');
  }
  const machine = buffer.readUInt16LE(peOff + 4);
  if (machine !== 0x8664) {
    throw new Error(`PE_UNSUPPORTED_MACHINE: expected x86_64 (0x8664), got 0x${machine.toString(16)}`);
  }
  const numSections = buffer.readUInt16LE(peOff + 6);
  const optSize = buffer.readUInt16LE(peOff + 20);
  const optOff = peOff + 24;
  const magic = buffer.readUInt16LE(optOff);
  if (magic !== 0x20b) {
    throw new Error(`PE_UNSUPPORTED_FORMAT: expected PE32+ (0x20b), got 0x${magic.toString(16)}`);
  }
  const sizeOfStackReserve = Number(buffer.readBigUInt64LE(optOff + 72));
  const sizeOfStackCommit = Number(buffer.readBigUInt64LE(optOff + 80));
  const secOff = optOff + optSize;
  const sections = {};
  for (let i = 0; i < numSections; i++) {
    const o = secOff + i * 40;
    if (o + 40 > buffer.length) break;
    const name = buffer.subarray(o, o + 8).toString('ascii').replace(/\0+$/, '');
    sections[name] = {
      vsize: buffer.readUInt32LE(o + 8),
      vaddr: buffer.readUInt32LE(o + 12),
      rsize: buffer.readUInt32LE(o + 16),
      rptr: buffer.readUInt32LE(o + 20),
    };
  }
  return { sizeOfStackReserve, sizeOfStackCommit, sections };
}

function buildPdataLookup(buffer, pdata) {
  if (!pdata || pdata.rsize < 12) return () => null;
  const entries = [];
  const end = Math.min(pdata.rptr + pdata.rsize, buffer.length);
  for (let off = pdata.rptr; off + 12 <= end; off += 12) {
    const start = buffer.readUInt32LE(off);
    const fnEnd = buffer.readUInt32LE(off + 4);
    if (start > 0 && fnEnd > start) entries.push({ start, end: fnEnd });
  }
  return rva => {
    let lo = 0;
    let hi = entries.length - 1;
    while (lo <= hi) {
      const mid = (lo + hi) >>> 1;
      const cur = entries[mid];
      if (rva < cur.start) hi = mid - 1;
      else if (rva >= cur.end) lo = mid + 1;
      else return cur;
    }
    return null;
  };
}

function hasPageProbeConstant(buffer, start, end) {
  const limit = Math.min(end, buffer.length);
  for (let i = Math.max(0, start); i + 4 <= limit; i++) {
    const v = buffer.readUInt32LE(i);
    if (v === 0x00001000 || v === 0xfffff000) return true;
  }
  for (let i = Math.max(0, start); i + 2 <= limit; i++) {
    if (buffer[i] === 0x00 && buffer[i + 1] === 0xf0) return true;
  }
  return false;
}

function findProbeStartOffset(buffer, textStart, textVaddr, gsLoadOff, findPdataFn) {
  const gsRva = textVaddr + (gsLoadOff - textStart);
  const pfn = findPdataFn(gsRva);
  if (pfn && pfn.end - pfn.start <= 128) {
    return pfn.start;
  }
  // Fallback for un-registered CRT/MinGW helper stubs (__chkstk / ___chkstk_ms):
  // scan backward up to 48 bytes for standard 16-byte aligned helper entry after int3/nop/ret.
  const minOff = Math.max(textStart, gsLoadOff - 48);
  let best = null;
  for (let off = gsLoadOff; off >= minOff; off--) {
    const rva = textVaddr + (off - textStart);
    if ((rva & 0x0f) !== 0) continue;
    const prev = off > textStart ? buffer[off - 1] : 0xcc;
    const cur = buffer[off];
    const looksLikePrologue =
      (cur === 0x48 && buffer[off + 1] === 0x83 && buffer[off + 2] === 0xec) || // sub rsp, imm8
      (cur === 0x51) || // push rcx (GNU ___chkstk_ms)
      (cur === 0x41 && (buffer[off + 1] === 0x52 || buffer[off + 1] === 0x53)); // push r10/r11
    if (looksLikePrologue && (prev === 0xcc || prev === 0x90 || prev === 0xc3 || prev === 0x00)) {
      best = rva;
      break;
    }
  }
  return best;
}

function findStackProbeRvas(buffer, text, findPdataFn) {
  const probeRvas = new Set();
  const start = text.rptr;
  const end = Math.min(text.rptr + text.rsize, buffer.length);
  // 1. MSVC __chkstk: loads TEB.StackLimit via `mov rXX, gs:[0x10]` and steps by 0x1000.
  for (let i = start; i + 9 <= end; i++) {
    // Match `mov rXX, gs:[0x10]` (TEB.StackLimit):
    // 65 (48|4c) 8b (modrm with mod=00, rm=100 => (b & 0xc7) === 0x04) 25 10 00 00 00
    if (
      buffer[i] === 0x65 &&
      (buffer[i + 1] === 0x48 || buffer[i + 1] === 0x4c) &&
      buffer[i + 2] === 0x8b &&
      (buffer[i + 3] & 0xc7) === 0x04 &&
      buffer[i + 4] === 0x25 &&
      buffer.readUInt32LE(i + 5) === 0x10
    ) {
      if (!hasPageProbeConstant(buffer, i - 16, i + 64)) continue;
      const entryRva = findProbeStartOffset(buffer, start, text.vaddr, i, findPdataFn);
      if (entryRva !== null) probeRvas.add(entryRva);
    }
  }
  // 2. MinGW GNU ___chkstk_ms: `push rcx (51); push rax (50); cmp rax, 0x1000 (48 3d 00 10 00 00)`.
  const gnuSig = Buffer.from([0x51, 0x50, 0x48, 0x3d, 0x00, 0x10, 0x00, 0x00]);
  let pos = start;
  while (pos + gnuSig.length <= end) {
    const idx = buffer.indexOf(gnuSig, pos);
    if (idx === -1 || idx + gnuSig.length > end) break;
    probeRvas.add(text.vaddr + (idx - start));
    pos = idx + 1;
  }
  return [...probeRvas].sort((a, b) => a - b);
}

function readPrecedingFrameSize(buffer, textStart, callOff) {
  const lookback = Math.max(textStart, callOff - 16);
  // Prefer the closest load into eax/rax immediately preceding the call.
  for (let k = callOff - 5; k >= lookback; k--) {
    if (buffer[k] === 0xb8) {
      // Check if prefixed by 0x48 (movabs rax, imm64 — needs 10 bytes, ignore if overlapping call)
      if (k > lookback && buffer[k - 1] === 0x48) {
        if (k - 1 + 10 <= callOff) {
          const val = Number(buffer.readBigUInt64LE(k + 1));
          if (val > 0 && val < 0x10000000) return val;
        }
        continue;
      }
      const val = buffer.readUInt32LE(k + 1);
      if (val > 0 && val < 0x10000000) return val;
    }
    if (
      k + 7 <= callOff &&
      buffer[k] === 0x48 &&
      buffer[k + 1] === 0xc7 &&
      buffer[k + 2] === 0xc0
    ) {
      const val = buffer.readUInt32LE(k + 3);
      if (val > 0 && val < 0x10000000) return val;
    }
  }
  return null;
}

function inspectPeStack(buffer, options = {}) {
  const minReserveBytes = options.minReserveBytes ?? DEFAULT_MIN_RESERVE_BYTES;
  const maxFrameBytes = options.maxFrameBytes ?? DEFAULT_MAX_FRAME_BYTES;
  const pe = parsePe64(buffer);
  const text = pe.sections['.text'];
  if (!text) throw new Error('PE_INVALID: missing .text section');

  const findPdataFn = buildPdataLookup(buffer, pe.sections['.pdata']);
  const probeRvas = findStackProbeRvas(buffer, text, findPdataFn);
  const probeSet = new Set(probeRvas);
  const frames = [];

  if (probeSet.size > 0) {
    const start = text.rptr;
    const end = Math.min(text.rptr + text.rsize, buffer.length);
    for (let off = start; off + 5 <= end; off++) {
      if (buffer[off] !== 0xe8) continue;
      const callRva = text.vaddr + (off - start);
      const target = (callRva + 5 + buffer.readInt32LE(off + 1)) >>> 0;
      if (!probeSet.has(target)) continue;
      const bytes = readPrecedingFrameSize(buffer, start, off);
      if (bytes !== null) {
        frames.push({ bytes, rva: callRva, probeRva: target });
      }
    }
  }

  frames.sort((a, b) => b.bytes - a.bytes);
  const maxObservedFrameBytes = frames.length ? frames[0].bytes : 0;
  const failures = [];
  if (buffer.length >= 2 * 1024 * 1024 && probeRvas.length === 0) {
    failures.push(
      'PE_STACK_PROBE_NOT_FOUND: no __chkstk / ___chkstk_ms helper found in a >2 MiB PE64 binary; update scripts/m1/check-pe-stack.js signature detection so oversized stack frames cannot bypass this gate.'
    );
  }
  if (pe.sizeOfStackReserve < minReserveBytes) {
    failures.push(
      `PE SizeOfStackReserve is ${pe.sizeOfStackReserve} bytes (${(pe.sizeOfStackReserve / 1024).toFixed(1)} KiB), ` +
        `below required ${minReserveBytes} bytes (${(minReserveBytes / 1024).toFixed(0)} KiB). ` +
        'Ensure src-tauri/build.rs sets /STACK:8388608 (MSVC) and -Wl,--stack,8388608 (GNU) for the helm binary.'
    );
  }
  if (maxObservedFrameBytes > maxFrameBytes) {
    const worst = frames[0];
    failures.push(
      `Largest stack frame is ${worst.bytes} bytes (${(worst.bytes / 1024).toFixed(1)} KiB) at RVA 0x${worst.rva.toString(16)}, ` +
        `exceeding limit ${maxFrameBytes} bytes (${(maxFrameBytes / 1024).toFixed(0)} KiB). ` +
        'Split giant match/tauri::generate_handler! blocks into #[inline(never)] domain dispatchers or Box large stack futures.'
    );
  }

  return {
    ok: failures.length === 0,
    sizeOfStackReserve: pe.sizeOfStackReserve,
    sizeOfStackCommit: pe.sizeOfStackCommit,
    probeRvas: probeRvas.map(r => `0x${r.toString(16)}`),
    probedCallCount: frames.length,
    maxObservedFrameBytes,
    topFrames: frames.slice(0, 5).map(f => ({
      bytes: f.bytes,
      kib: Number((f.bytes / 1024).toFixed(1)),
      rva: `0x${f.rva.toString(16)}`,
    })),
    failures,
  };
}

function main(argv) {
  let filePath = null;
  let minReserveBytes = DEFAULT_MIN_RESERVE_BYTES;
  let maxFrameBytes = DEFAULT_MAX_FRAME_BYTES;
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === '--min-reserve-mb' && argv[i + 1]) {
      minReserveBytes = Number(argv[++i]) * 1024 * 1024;
    } else if (arg === '--max-frame-kb' && argv[i + 1]) {
      maxFrameBytes = Number(argv[++i]) * 1024;
    } else if (!arg.startsWith('-')) {
      filePath = arg;
    }
  }
  if (!filePath) {
    console.error('Usage: node scripts/m1/check-pe-stack.js <path-to-helm.exe> [--min-reserve-mb 8] [--max-frame-kb 512]');
    process.exit(2);
  }
  const abs = path.resolve(filePath);
  const report = inspectPeStack(fs.readFileSync(abs), { minReserveBytes, maxFrameBytes });
  console.log(JSON.stringify({ binary: abs, ...report }, null, 2));
  if (!report.ok) {
    for (const msg of report.failures) console.error(`[PE-STACK-GATE] ${msg}`);
    process.exit(1);
  }
}

if (require.main === module) {
  main(process.argv.slice(2));
}

module.exports = {
  DEFAULT_MIN_RESERVE_BYTES,
  DEFAULT_MAX_FRAME_BYTES,
  inspectPeStack,
};
