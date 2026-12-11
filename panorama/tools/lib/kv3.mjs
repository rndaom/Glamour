/**
 * Pure Node.js Source 2 Resource & Binary KeyValues3 (version 5) reader/writer.
 * Compiles standalone Panorama layouts (.vxml_c), stylesheets (.vcss_c), and scripts (.vjs_c),
 * and patches stock .vxml_c layouts with exact structural round-trip verification.
 */
import zlib from 'node:zlib';

export const KV3_MAGIC_V5 = 0x4b563305;
export const KV3_FORMAT_GENERIC = Buffer.from('7c161274e9069846aff2e63eb59037e7', 'hex');

export class Kv3String {
  constructor(value, flag = 0) {
    this.value = String(value);
    this.flag = flag;
  }
  toString() {
    return this.value;
  }
}

export class Kv3U32 {
  constructor(value) {
    this.value = value >>> 0;
  }
}

export const u32 = (value) => new Kv3U32(value);

/** Pure JS LZ4 raw block decompressor (KV3 v5 comp == 1). */
export function lz4DecompressBlock(src, expectedSize) {
  if (!Number.isInteger(expectedSize) || expectedSize < 0) {
    throw new Error(`Invalid LZ4 expectedSize: ${expectedSize}`);
  }
  const out = Buffer.allocUnsafe(expectedSize);
  let i = 0;
  let o = 0;
  const n = src.length;
  while (i < n) {
    const token = src[i++];
    let litLen = token >> 4;
    if (litLen === 15) {
      let b;
      do {
        if (i >= n) throw new Error('Truncated LZ4 literal length');
        b = src[i++];
        litLen += b;
      } while (b === 255);
    }
    if (litLen > 0) {
      if (i + litLen > n) throw new Error('LZ4 literal extends past source buffer');
      if (o + litLen > expectedSize) throw new Error('LZ4 literal exceeds expected output size');
      src.copy(out, o, i, i + litLen);
      i += litLen;
      o += litLen;
    }
    if (i >= n) break;
    if (i + 2 > n) throw new Error('Truncated LZ4 match offset');
    const offset = src[i] | (src[i + 1] << 8);
    i += 2;
    if (offset === 0 || offset > o) {
      throw new Error(`Invalid LZ4 back-reference offset ${offset} at output position ${o}`);
    }
    let matchLen = (token & 15) + 4;
    if ((token & 15) === 15) {
      let b;
      do {
        if (i >= n) throw new Error('Truncated LZ4 match length');
        b = src[i++];
        matchLen += b;
      } while (b === 255);
    }
    if (o + matchLen > expectedSize) {
      throw new Error('LZ4 match extends past expected output size');
    }
    let pos = o - offset;
    for (let k = 0; k < matchLen; k++) out[o++] = out[pos++];
  }
  if (o !== expectedSize) {
    throw new Error(`LZ4 size mismatch: got ${o}, expected ${expectedSize}`);
  }
  return out;
}

/** Read a Source 2 compiled resource file's header and block list. */
export function readResourceBlocks(buf) {
  const fileSize = buf.readUInt32LE(0);
  const headerVersion = buf.readUInt16LE(4);
  const resourceVersion = buf.readUInt16LE(6);
  const blockOffset = buf.readUInt32LE(8);
  const blockCount = buf.readUInt32LE(12);
  let pos = 8 + blockOffset;
  const blocks = [];
  for (let i = 0; i < blockCount; i++) {
    const type = buf.subarray(pos, pos + 4).toString('latin1');
    const relOffset = buf.readUInt32LE(pos + 4);
    const size = buf.readUInt32LE(pos + 8);
    const absOffset = pos + 4 + relOffset;
    blocks.push({ type, offset: absOffset, size, data: buf.subarray(absOffset, absOffset + size) });
    pos += 12;
  }
  return { fileSize, headerVersion, resourceVersion, blocks };
}

/** Pack blocks into a Source 2 compiled resource file (16-byte aligned blocks). */
export function buildResource(version, parts) {
  const headerSize = 16 + 12 * parts.length;
  const chunks = [Buffer.alloc(headerSize)];
  let cursor = headerSize;
  const placed = [];
  for (const [kind, blob] of parts) {
    const pad = (16 - (cursor % 16)) % 16;
    if (pad > 0) {
      chunks.push(Buffer.alloc(pad));
      cursor += pad;
    }
    placed.push({ kind, at: cursor, size: blob.length });
    chunks.push(blob);
    cursor += blob.length;
  }
  const out = Buffer.concat(chunks, cursor);
  out.writeUInt32LE(out.length, 0);
  out.writeUInt16LE(12, 4);
  out.writeUInt16LE(version, 6);
  out.writeUInt32LE(8, 8);
  out.writeUInt32LE(parts.length, 12);
  for (let i = 0; i < placed.length; i++) {
    const entry = 16 + 12 * i;
    out.write(placed[i].kind, entry, 4, 'latin1');
    out.writeUInt32LE(placed[i].at - (entry + 4), entry + 4);
    out.writeUInt32LE(placed[i].size, entry + 8);
  }
  return out;
}

/** Decode a Binary KeyValues3 version 5 buffer into plain JS objects/arrays/primitives. */
export function decodeKv3(buf) {
  const magic = buf.readUInt32LE(0);
  if (magic !== KV3_MAGIC_V5) {
    throw new Error(`Unsupported KV3 magic 0x${magic.toString(16)}`);
  }
  let o = 20;
  const rU32 = () => {
    const v = buf.readUInt32LE(o);
    o += 4;
    return v;
  };
  const rU16 = () => {
    const v = buf.readUInt16LE(o);
    o += 2;
    return v;
  };
  const rI32 = () => {
    const v = buf.readInt32LE(o);
    o += 4;
    return v;
  };
  const comp = rU32();
  /* dictId */ rU16();
  /* frame */ rU16();
  const nb1 = rI32();
  const nb4 = rI32();
  const nb8 = rI32();
  const ntypes = rI32();
  /* nobj16 */ rU16();
  /* narr16 */ rU16();
  /* usize */ rI32();
  /* csize */ rI32();
  const nblobs = rI32();
  /* blobbytes */ rI32();
  const nb2 = rI32();
  /* szblk */ rI32();
  const u1 = rI32();
  const c1 = rI32();
  const u2 = rI32();
  const c2 = rI32();
  const b1 = rI32();
  const b2 = rI32();
  const b4 = rI32();
  const b8 = rI32();
  /* nnodes */ rI32();
  const nobj = rI32();
  /* narr */ rI32();
  /* nelem */ rI32();

  const take = (uncompSize, compSize) => {
    if (comp === 0) {
      const slice = buf.subarray(o, o + uncompSize);
      o += uncompSize;
      return slice;
    }
    if (comp === 1) {
      const slice = lz4DecompressBlock(buf.subarray(o, o + compSize), uncompSize);
      o += compSize;
      return slice;
    }
    if (comp === 2) {
      const slice = zlib.zstdDecompressSync(buf.subarray(o, o + compSize));
      o += compSize;
      return slice;
    }
    throw new Error(`Unsupported KV3 compression ${comp}`);
  };
  const buf1 = take(u1, c1);
  const buf2 = take(u2, c2);
  if (nblobs !== 0) throw new Error('KV3 binary blobs are not supported');

  const shortsStart = nb2 > 0 ? (nb1 + 1) & ~1 : nb1;
  const A2 = nb2 > 0 ? buf1.subarray(shortsStart, shortsStart + nb2 * 2) : Buffer.alloc(0);
  const shortsEnd = shortsStart + nb2 * 2;
  const so = nb4 > 0 ? (shortsEnd + 3) & ~3 : shortsEnd;
  const A4 = nb4 > 0 ? buf1.subarray(so, so + nb4 * 4) : Buffer.alloc(0);
  const nstr = nb4 > 0 ? A4.readInt32LE(0) : 0;
  // Trailing bytes in buf1[0..nb1] after the nstr null-terminated strings are aux_b1 bytes.
  const strs = [];
  let sStart = 0;
  for (let i = 0; i < nb1 && strs.length < nstr; i++) {
    if (buf1[i] === 0) {
      strs.push(buf1.subarray(sStart, i).toString('utf8'));
      sStart = i + 1;
    }
  }
  if (nstr !== strs.length) {
    throw new Error(`KV3 string table mismatch: ${nstr} vs ${strs.length}`);
  }
  const A1 = buf1.subarray(sStart, nb1);
  const intsEnd = so + nb4 * 4;
  const a8Start = nb8 > 0 ? (intsEnd + 7) & ~7 : intsEnd;
  const A8 = nb8 > 0 ? buf1.subarray(a8Start, a8Start + nb8 * 8) : Buffer.alloc(0);

  let p = nobj * 4;
  const objLens = new Int32Array(nobj);
  for (let i = 0; i < nobj; i++) objLens[i] = buf2.readInt32LE(i * 4);
  const L1 = buf2.subarray(p, p + b1);
  p += b1;
  let L2 = Buffer.alloc(0);
  if (b2) {
    p = (p + 1) & ~1;
    L2 = buf2.subarray(p, p + b2 * 2);
    p += b2 * 2;
  }
  if (b4) p = (p + 3) & ~3;
  const L4 = buf2.subarray(p, p + b4 * 4);
  p += b4 * 4;
  let L8 = Buffer.alloc(0);
  if (b8) {
    p = (p + 7) & ~7;
    L8 = buf2.subarray(p, p + b8 * 8);
    p += b8 * 8;
  }
  const types = buf2.subarray(p, p + ntypes);
  p += ntypes;
  if (buf2.readUInt32LE(p) !== 0xffeedd00) throw new Error('KV3 trailer mismatch');

  let tPos = 0;
  let i4Pos = 0;
  let i2Pos = 0;
  let oPos = 0;
  let i1Pos = 0;
  let a1Pos = 0;
  let a2Pos = 0;
  let a4Pos = nb4 > 0 ? 4 : 0;
  let a8Pos = 0;
  let i8Pos = 0;
  const nextA1 = () => A1[a1Pos++];
  const nextA2 = () => {
    const v = A2.readInt16LE(a2Pos);
    a2Pos += 2;
    return v;
  };
  const nextAU2 = () => {
    const v = A2.readUInt16LE(a2Pos);
    a2Pos += 2;
    return v;
  };
  const nextA4 = () => {
    const v = A4.readInt32LE(a4Pos);
    a4Pos += 4;
    return v;
  };
  const nextAF4 = () => {
    const v = A4.readFloatLE(a4Pos);
    a4Pos += 4;
    return v;
  };
  const nextAI8 = () => {
    const v = A8.readBigInt64LE(a8Pos);
    a8Pos += 8;
    return v;
  };
  const nextAU8 = () => {
    const v = A8.readBigUInt64LE(a8Pos);
    a8Pos += 8;
    return v;
  };
  const nextAF8 = () => {
    const v = A8.readDoubleLE(a8Pos);
    a8Pos += 8;
    return v;
  };
  const nextI2 = () => {
    const v = L2.readInt16LE(i2Pos);
    i2Pos += 2;
    return v;
  };
  const nextU2 = () => {
    const v = L2.readUInt16LE(i2Pos);
    i2Pos += 2;
    return v;
  };
  const nextI4 = () => {
    const v = L4.readInt32LE(i4Pos);
    i4Pos += 4;
    return v;
  };
  const nextF4 = () => {
    const v = L4.readFloatLE(i4Pos);
    i4Pos += 4;
    return v;
  };
  const nextI8 = () => {
    const v = L8.readBigInt64LE(i8Pos);
    i8Pos += 8;
    return v;
  };
  const nextU8 = () => {
    const v = L8.readBigUInt64LE(i8Pos);
    i8Pos += 8;
    return v;
  };
  const nextF8 = () => {
    const v = L8.readDoubleLE(i8Pos);
    i8Pos += 8;
    return v;
  };
  const nextType = () => {
    const raw = types[tPos++];
    const flag = raw & 0x80 ? types[tPos++] : 0;
    return [raw & 0x7f, flag];
  };
  const strAt = (idx) => (idx >= 0 && idx < strs.length ? strs[idx] : '');

  const readVal = (t, f, aux = false) => {
    switch (t) {
      case 1:
        return null;
      case 13:
        return true;
      case 14:
        return false;
      case 15:
        return 0;
      case 16:
        return 1;
      case 17:
        return ['f64', 0];
      case 18:
        return ['f64', 1];
      case 19:
        return ['f64', aux ? nextAF4() : nextF4()];
      case 20:
        return aux ? nextA2() : nextI2();
      case 21:
        return aux ? nextAU2() : nextU2();
      case 22: {
        const b = aux ? nextA1() : L1[i1Pos++];
        return b >= 128 ? b - 256 : b;
      }
      case 23:
        return aux ? nextA1() : L1[i1Pos++];
      case 6: {
        const v = strAt(aux ? nextA4() : nextI4());
        return f ? new Kv3String(v, f) : v;
      }
      case 11:
        return aux ? nextA4() : nextI4();
      case 12:
        return new Kv3U32((aux ? nextA4() : nextI4()) >>> 0);
      case 26:
        return new Kv3U32(0);
      case 27:
        return new Kv3U32(1);
      case 3:
        return ['i64', aux ? nextAI8() : nextI8()];
      case 4:
        return ['u64', aux ? nextAU8() : nextU8()];
      case 5:
        return ['f64', aux ? nextAF8() : nextF8()];
      case 2:
        return Boolean(aux ? nextA1() : L1[i1Pos++]);
      case 8: {
        const len = nextI4();
        const arr = new Array(len);
        for (let i = 0; i < len; i++) {
          const [st, sf] = nextType();
          arr[i] = readVal(st, sf);
        }
        return arr;
      }
      case 10:
      case 24:
      case 25: {
        const len = t === 10 ? nextI4() : L1[i1Pos++];
        const [st, sf] = nextType();
        const arr = new Array(len);
        for (let i = 0; i < len; i++) arr[i] = readVal(st, sf, t === 25);
        return arr;
      }
      case 9: {
        const len = objLens[oPos++];
        const obj = {};
        for (let i = 0; i < len; i++) {
          const [st, sf] = nextType();
          const key = strAt(nextI4());
          obj[key] = readVal(st, sf);
        }
        return obj;
      }
      default:
        throw new Error(`Unsupported KV3 value type ${t}`);
    }
  };

  const [rt, rf] = nextType();
  const root = readVal(rt, rf);
  if (
    tPos !== types.length ||
    i2Pos !== L2.length ||
    i4Pos !== L4.length ||
    i8Pos !== L8.length ||
    oPos !== nobj ||
    i1Pos !== L1.length ||
    a1Pos !== A1.length ||
    a2Pos !== A2.length ||
    a4Pos !== A4.length ||
    a8Pos !== A8.length
  ) {
    throw new Error('KV3 decode did not consume all buffer bytes');
  }
  return root;
}

/** Encode a JS structure as uncompressed Binary KeyValues3 version 5. */
export function encodeKv3(root, fmt = KV3_FORMAT_GENERIC) {
  const strMap = new Map();
  const strList = [];
  const l4 = [];
  const l8 = [];
  const types = [];
  const objLens = [];
  let nodes = 0;
  let arrCount = 0;

  const sid = (s) => {
    if (s === '') return -1;
    let id = strMap.get(s);
    if (id === undefined) {
      id = strList.length;
      strMap.set(s, id);
      strList.push(s);
    }
    return id;
  };

  const writeVal = (v) => {
    nodes++;
    if (v === null || v === undefined) {
      types.push(1);
    } else if (v === true) {
      types.push(13);
    } else if (v === false) {
      types.push(14);
    } else if (v instanceof Kv3U32) {
      if (v.value === 0) types.push(26);
      else if (v.value === 1) types.push(27);
      else {
        types.push(12);
        l4.push(v.value | 0);
      }
    } else if (typeof v === 'bigint') {
      if (v > 0x7fffffffffffffffn) {
        types.push(4);
        l8.push({ kind: 'u64', value: v });
      } else {
        types.push(3);
        l8.push({ kind: 'i64', value: v });
      }
    } else if (typeof v === 'number') {
      if (!Number.isInteger(v) || v < -2147483648 || v > 2147483647) {
        types.push(5);
        l8.push({ kind: 'f64', value: v });
      } else if (v === 0) {
        types.push(15);
      } else if (v === 1) {
        types.push(16);
      } else {
        types.push(11);
        l4.push(v | 0);
      }
    } else if (v instanceof Kv3String) {
      if (v.flag) types.push(6 | 0x80, v.flag);
      else types.push(6);
      l4.push(sid(v.value));
    } else if (typeof v === 'string') {
      types.push(6);
      l4.push(sid(v));
    } else if (
      Array.isArray(v) &&
      v.length === 2 &&
      ((v[0] === 'i64' && (typeof v[1] === 'bigint' || typeof v[1] === 'number')) ||
        (v[0] === 'u64' && (typeof v[1] === 'bigint' || typeof v[1] === 'number')) ||
        (v[0] === 'f64' && typeof v[1] === 'number'))
    ) {
      if (v[0] === 'i64') {
        types.push(3);
        l8.push({ kind: 'i64', value: BigInt(v[1]) });
      } else if (v[0] === 'u64') {
        types.push(4);
        l8.push({ kind: 'u64', value: BigInt(v[1]) });
      } else {
        types.push(5);
        l8.push({ kind: 'f64', value: v[1] });
      }
    } else if (Array.isArray(v)) {
      types.push(8);
      arrCount++;
      l4.push(v.length);
      for (let i = 0; i < v.length; i++) writeVal(v[i]);
    } else if (typeof v === 'object') {
      const entries = Object.entries(v);
      types.push(9);
      objLens.push(entries.length);
      for (const [k, val] of entries) {
        l4.push(sid(k));
        writeVal(val);
      }
    } else {
      throw new TypeError(`Unsupported KV3 encode type: ${typeof v}`);
    }
  };
  writeVal(root);

  const strBufs = strList.map((s) => Buffer.concat([Buffer.from(s, 'utf8'), Buffer.from([0])]));
  const sb = Buffer.concat(strBufs);
  const pad1 = (4 - (sb.length % 4)) % 4;
  const nstrBuf = Buffer.alloc(4);
  nstrBuf.writeInt32LE(strList.length, 0);
  const buf1 = Buffer.concat([sb, Buffer.alloc(pad1), nstrBuf]);

  const objBuf = Buffer.alloc(objLens.length * 4);
  for (let i = 0; i < objLens.length; i++) objBuf.writeInt32LE(objLens[i], i * 4);
  const l4Buf = Buffer.alloc(l4.length * 4);
  for (let i = 0; i < l4.length; i++) l4Buf.writeInt32LE(l4[i], i * 4);
  const padBeforeL4 = l4.length ? (4 - (objBuf.length % 4)) % 4 : 0;
  const posAfterL4 = objBuf.length + padBeforeL4 + l4Buf.length;
  const padBeforeL8 = l8.length ? (8 - (posAfterL4 % 8)) % 8 : 0;
  const l8Buf = Buffer.alloc(l8.length * 8);
  for (let i = 0; i < l8.length; i++) {
    const item = l8[i];
    if (item.kind === 'i64') l8Buf.writeBigInt64LE(item.value, i * 8);
    else if (item.kind === 'u64') l8Buf.writeBigUInt64LE(item.value, i * 8);
    else l8Buf.writeDoubleLE(item.value, i * 8);
  }
  const typeBuf = Buffer.from(types);
  const trailer = Buffer.alloc(4);
  trailer.writeUInt32LE(0xffeedd00, 0);
  const buf2 = Buffer.concat([
    objBuf,
    Buffer.alloc(padBeforeL4),
    l4Buf,
    Buffer.alloc(padBeforeL8),
    l8Buf,
    typeBuf,
    trailer,
  ]);

  const hdr = Buffer.alloc(20 + 100);
  hdr.writeUInt32LE(KV3_MAGIC_V5, 0);
  fmt.copy(hdr, 4, 0, 16);
  let o = 20;
  const wU32 = (x) => {
    hdr.writeUInt32LE(x >>> 0, o);
    o += 4;
  };
  const wU16 = (x) => {
    hdr.writeUInt16LE(x & 0xffff, o);
    o += 2;
  };
  const wI32 = (x) => {
    hdr.writeInt32LE(x | 0, o);
    o += 4;
  };
  wU32(0);
  wU16(0);
  wU16(0);
  wI32(sb.length);
  wI32(1);
  wI32(0);
  wI32(types.length);
  wU16(Math.min(objLens.length, 65535));
  wU16(Math.min(arrCount, 65535));
  wI32(buf1.length + buf2.length);
  wI32(buf1.length + buf2.length);
  wI32(0);
  wI32(0);
  wI32(0);
  wI32(0);
  wI32(buf1.length);
  wI32(0);
  wI32(buf2.length);
  wI32(0);
  wI32(0);
  wI32(0);
  wI32(l4.length);
  wI32(l8.length);
  wI32(nodes);
  wI32(objLens.length);
  wI32(arrCount);
  wI32(0);
  return Buffer.concat([hdr, buf1, buf2]);
}

/** Build a compiled Panorama JavaScript resource (.vjs_c). */
export function buildScriptResource(name, sourceBuf) {
  const buf = Buffer.isBuffer(sourceBuf) ? sourceBuf : Buffer.from(sourceBuf, 'utf8');
  const crc = zlib.crc32(buf) >>> 0;
  const red = {
    m_InputDependencies: [
      {
        m_RelativeFilename: `panorama/scripts/${name}.js`,
        m_SearchPath: 'citadel/glamour',
        m_nFileCRC: u32(crc),
        m_bOptional: false,
        m_bFileExists: true,
        m_bIsGameFile: false,
      },
    ],
    m_AdditionalInputDependencies: [],
    m_ArgumentDependencies: [
      {
        m_ParameterName: '___OverrideInputData___',
        m_ParameterType: 'BinaryBlobArg',
        m_nFingerprint: 0,
        m_nFingerprintDefault: 0,
      },
    ],
    m_SpecialDependencies: [
      {
        m_String: 'JavaScript Compiler Version',
        m_CompilerIdentifier: 'CompileJavaScript',
        m_nFingerprint: u32(4),
        m_nUserData: 0,
      },
      {
        m_String: 'Panorama Preprocessor Presence/Version',
        m_CompilerIdentifier: 'CompileJavaScript',
        m_nFingerprint: 0,
        m_nUserData: 0,
      },
    ],
    m_AdditionalRelatedFiles: [],
    m_ChildResourceList: [],
    m_WeakReferenceList: [],
    m_SearchableUserData: { IsChildResource: 0 },
    m_SubassetReferences: null,
    m_SubassetDefinitions: null,
  };
  return buildResource(4, [
    ['RED2', encodeKv3(red)],
    ['DATA', buf],
  ]);
}

/** Build a compiled Panorama CSS resource (.vcss_c). */
export function buildStyleResource(name, sourceBuf) {
  const buf = Buffer.isBuffer(sourceBuf) ? sourceBuf : Buffer.from(sourceBuf, 'utf8');
  const crc = zlib.crc32(buf) >>> 0;
  const red = {
    m_InputDependencies: [
      {
        m_RelativeFilename: `panorama/styles/${name}.css`,
        m_SearchPath: 'citadel/glamour',
        m_nFileCRC: u32(crc),
        m_bOptional: false,
        m_bFileExists: true,
        m_bIsGameFile: false,
      },
    ],
    m_AdditionalInputDependencies: [],
    m_ArgumentDependencies: [
      {
        m_ParameterName: '___OverrideInputData___',
        m_ParameterType: 'BinaryBlobArg',
        m_nFingerprint: 0,
        m_nFingerprintDefault: 0,
      },
    ],
    m_SpecialDependencies: [
      {
        m_String: 'Panorama Preprocessor Presence/Version',
        m_CompilerIdentifier: 'CompilePanorama',
        m_nFingerprint: 0,
        m_nUserData: 0,
      },
      {
        m_String: 'Panorama Style Compiler Version',
        m_CompilerIdentifier: 'CompilePanorama',
        m_nFingerprint: u32(9),
        m_nUserData: 0,
      },
    ],
    m_AdditionalRelatedFiles: [],
    m_ChildResourceList: [],
    m_WeakReferenceList: [],
    m_SearchableUserData: { IsChildResource: 0 },
    m_SubassetReferences: null,
    m_SubassetDefinitions: null,
  };
  const prefix = Buffer.alloc(6);
  prefix.writeUInt32LE(crc, 0);
  prefix.writeUInt16LE(0, 4);
  return buildResource(3, [
    ['RED2', encodeKv3(red)],
    ['DATA', Buffer.concat([prefix, buf])],
  ]);
}

/** Build a standalone compiled Panorama XML layout resource (.vxml_c) from an AST root object. */
export function buildLayoutResource(name, rootAst) {
  const tree = { m_AST: { m_pRoot: rootAst } };
  const laco = encodeKv3(tree);
  decodeKv3(laco);
  const crc = zlib.crc32(laco) >>> 0;
  const red = {
    m_InputDependencies: [
      {
        m_RelativeFilename: `panorama/layout/${name}.xml`,
        m_SearchPath: 'citadel/glamour',
        m_nFileCRC: u32(crc),
        m_bOptional: false,
        m_bFileExists: true,
        m_bIsGameFile: false,
      },
    ],
    m_AdditionalInputDependencies: [],
    m_ArgumentDependencies: [
      {
        m_ParameterName: '___OverrideInputData___',
        m_ParameterType: 'BinaryBlobArg',
        m_nFingerprint: 0,
        m_nFingerprintDefault: 0,
      },
    ],
    m_SpecialDependencies: [
      {
        m_String: 'Panorama Preprocessor Presence/Version',
        m_CompilerIdentifier: 'CompilePanorama',
        m_nFingerprint: 0,
        m_nUserData: 0,
      },
      {
        m_String: 'Panorama Layout Compiler Version',
        m_CompilerIdentifier: 'CompilePanorama',
        m_nFingerprint: u32(10),
        m_nUserData: 0,
      },
    ],
    m_AdditionalRelatedFiles: [],
    m_ChildResourceList: [],
    m_WeakReferenceList: [],
    m_SearchableUserData: { IsChildResource: 0 },
    m_SubassetReferences: null,
    m_SubassetDefinitions: null,
  };
  const data = Buffer.alloc(6);
  data.writeUInt32LE(crc, 0);
  data.writeUInt16LE(0, 4);
  return buildResource(3, [
    ['RED2', encodeKv3(red)],
    ['DATA', data],
    ['LaCo', laco],
  ]);
}
