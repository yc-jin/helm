'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const { inspectPeStack } = require('../../scripts/m1/check-pe-stack.js');

function buildSyntheticPe64({ stackReserve, frameBytes, gnuStyle = false }) {
  const peOff = 0x80;
  const optSize = 0xf0;
  const secOff = peOff + 24 + optSize;
  const textRawOff = 0x400;
  const textVaddr = 0x1000;
  const textSize = 0x400;
  const buf = Buffer.alloc(textRawOff + textSize, 0x90);
  buf.fill(0, 0, textRawOff);

  // DOS + PE64 headers
  buf.write('MZ', 0, 'ascii');
  buf.writeUInt32LE(peOff, 0x3c);
  buf.writeUInt32LE(0x00004550, peOff); // PE\0\0
  buf.writeUInt16LE(0x8664, peOff + 4); // x86_64
  buf.writeUInt16LE(1, peOff + 6); // 1 section (.text)
  buf.writeUInt16LE(optSize, peOff + 20);
  const optOff = peOff + 24;
  buf.writeUInt16LE(0x20b, optOff); // PE32+
  buf.writeBigUInt64LE(BigInt(stackReserve), optOff + 72);
  buf.writeBigUInt64LE(4096n, optOff + 80);

  // .text section header
  buf.write('.text', secOff, 'ascii');
  buf.writeUInt32LE(textSize, secOff + 8);
  buf.writeUInt32LE(textVaddr, secOff + 12);
  buf.writeUInt32LE(textSize, secOff + 16);
  buf.writeUInt32LE(textRawOff, secOff + 20);

  // Synthetic stack-probe stub at .text+0x100 (16-byte aligned, preceded by int3)
  buf[textRawOff + 0xff] = 0xcc;
  const probeOff = textRawOff + 0x100;
  const probeRva = textVaddr + 0x100;
  const stub = gnuStyle
    ? Buffer.from([
        0x51, 0x50, // push rcx; push rax
        0x48, 0x3d, 0x00, 0x10, 0x00, 0x00, // cmp rax, 0x1000
        0x48, 0x8d, 0x4c, 0x24, 0x18, // lea rcx, [rsp+0x18]
        0xc3, // ret
      ])
    : Buffer.from([
        0x48, 0x83, 0xec, 0x10, // sub rsp, 0x10
        0x65, 0x4c, 0x8b, 0x1c, 0x25, 0x10, 0x00, 0x00, 0x00, // mov r11, gs:[0x10]
        0x4d, 0x8d, 0x9b, 0x00, 0xf0, 0xff, 0xff, // lea r11, [r11-0x1000]
        0xc3, // ret
      ]);
  stub.copy(buf, probeOff);

  // Caller at .text+0x20: mov eax, frameBytes; call probeRva
  const callerOff = textRawOff + 0x20;
  buf[callerOff] = 0xb8;
  buf.writeUInt32LE(frameBytes, callerOff + 1);
  const callOff = callerOff + 5;
  const callRva = textVaddr + 0x25;
  buf[callOff] = 0xe8;
  buf.writeInt32LE(probeRva - (callRva + 5), callOff + 1);

  return buf;
}

test('check-pe-stack passes when SizeOfStackReserve >= 8 MiB and max frame <= 512 KiB', () => {
  const pe = buildSyntheticPe64({ stackReserve: 8 * 1024 * 1024, frameBytes: 96 * 1024 });
  const res = inspectPeStack(pe);
  assert.equal(res.ok, true);
  assert.equal(res.maxObservedFrameBytes, 96 * 1024);
  assert.deepEqual(res.failures, []);
});

test('check-pe-stack rejects 1 MiB default Windows stack reserve', () => {
  const pe = buildSyntheticPe64({ stackReserve: 1024 * 1024, frameBytes: 64 * 1024 });
  const res = inspectPeStack(pe);
  assert.equal(res.ok, false);
  assert.ok(res.failures.some(msg => msg.includes('SizeOfStackReserve')));
});

test('check-pe-stack rejects oversized >512 KiB MSVC __chkstk frame (v0.1.19 crash regression)', () => {
  const pe = buildSyntheticPe64({ stackReserve: 8 * 1024 * 1024, frameBytes: 1066408, gnuStyle: false });
  const res = inspectPeStack(pe);
  assert.equal(res.ok, false);
  assert.equal(res.maxObservedFrameBytes, 1066408);
  assert.ok(res.failures.some(msg => msg.includes('Largest stack frame')));
});

test('check-pe-stack detects oversized GNU ___chkstk_ms frames too', () => {
  const pe = buildSyntheticPe64({ stackReserve: 8 * 1024 * 1024, frameBytes: 700 * 1024, gnuStyle: true });
  const res = inspectPeStack(pe);
  assert.equal(res.ok, false);
  assert.equal(res.maxObservedFrameBytes, 700 * 1024);
});
