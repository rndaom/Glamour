/**
 * Pure Node.js Source 2 VPK (version 2) reader and writer.
 * Uses ArchiveMD5SectionSize = 0 and PreloadBytes = 0 for full Source 2 compatibility.
 */
import crypto from 'node:crypto';
import fs from 'node:fs';
import zlib from 'node:zlib';

const VPK_SIGNATURE = 0x55aa1234;

/** Parse a VPK v2 buffer into a directory index Map<path, entry>. */
export function parseVpkBuffer(buf, dirPath = '<memory>') {
  const sig = buf.readUInt32LE(0);
  const ver = buf.readUInt32LE(4);
  const treeSize = buf.readUInt32LE(8);
  if (sig !== VPK_SIGNATURE || ver !== 2) {
    throw new Error(`${dirPath}: not a version 2 VPK`);
  }
  let o = 28;
  const base = o + treeSize;
  const readStr = () => {
    const end = buf.indexOf(0, o);
    if (end < 0) {
      throw new Error(`${dirPath}: unterminated VPK directory string at offset ${o}`);
    }
    const str = buf.subarray(o, end).toString('latin1');
    o = end + 1;
    return str;
  };
  const entries = new Map();
  while (true) {
    const ext = readStr();
    if (!ext) break;
    while (true) {
      const dir = readStr();
      if (!dir) break;
      while (true) {
        const name = readStr();
        if (!name) break;
        const crc = buf.readUInt32LE(o);
        const preloadBytes = buf.readUInt16LE(o + 4);
        const archiveIndex = buf.readUInt16LE(o + 6);
        const entryOffset = buf.readUInt32LE(o + 8);
        const entryLength = buf.readUInt32LE(o + 12);
        o += 18;
        const preload = buf.subarray(o, o + preloadBytes);
        o += preloadBytes;
        const fileName = ext === ' ' ? name : `${name}.${ext}`;
        const fullPath = dir === ' ' ? fileName : `${dir}/${fileName}`;
        entries.set(fullPath, { crc, archiveIndex, entryOffset, entryLength, preload, base });
      }
    }
  }
  return { buf, dirPath, entries };
}

/** Parse a VPK v2 file on disk into a directory index. */
export function readVpkIndex(dirPath) {
  return parseVpkBuffer(fs.readFileSync(dirPath), dirPath);
}

/** Read one file from an indexed VPK (either inline or from pakNN_NNN.vpk). */
export function readVpkFile(index, wantPath) {
  const entry = index.entries.get(wantPath);
  if (!entry) throw new Error(`File not found in VPK: ${wantPath}`);
  if (entry.archiveIndex === 0x7fff) {
    const start = entry.base + entry.entryOffset;
    const end = start + entry.entryLength;
    if (end > index.buf.length) {
      throw new Error(`Truncated inline VPK entry ${wantPath}: need ${end} bytes, have ${index.buf.length}`);
    }
    const body = index.buf.subarray(start, end);
    return entry.preload.length ? Buffer.concat([entry.preload, body]) : Buffer.from(body);
  }
  if (!/_dir\.vpk$/i.test(index.dirPath)) {
    throw new Error(`Cannot resolve archive chunk for non-_dir.vpk path: ${index.dirPath}`);
  }
  const archPath = index.dirPath.replace(
    /_dir\.vpk$/i,
    `_${String(entry.archiveIndex).padStart(3, '0')}.vpk`,
  );
  const fd = fs.openSync(archPath, 'r');
  try {
    const body = Buffer.allocUnsafe(entry.entryLength);
    let totalRead = 0;
    while (totalRead < entry.entryLength) {
      const n = fs.readSync(
        fd,
        body,
        totalRead,
        entry.entryLength - totalRead,
        entry.entryOffset + totalRead,
      );
      if (n <= 0) {
        throw new Error(
          `Short read from ${archPath} for ${wantPath}: got ${totalRead}/${entry.entryLength} bytes`,
        );
      }
      totalRead += n;
    }
    return entry.preload.length ? Buffer.concat([entry.preload, body]) : body;
  } finally {
    fs.closeSync(fd);
  }
}

/** Pack a map or record of { 'path/name.ext': Buffer } into a self-contained VPK v2 buffer. */
export function vpkWrite(files) {
  const entries = files instanceof Map ? [...files.entries()] : Object.entries(files);
  entries.sort((a, b) => (a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0));
  const tree = new Map();
  for (const [full, raw] of entries) {
    const buf = Buffer.isBuffer(raw) ? raw : Buffer.from(raw);
    const slash = full.lastIndexOf('/');
    const dir = slash >= 0 ? full.slice(0, slash) : ' ';
    const file = slash >= 0 ? full.slice(slash + 1) : full;
    const dot = file.lastIndexOf('.');
    const hasExt = dot > 0 && dot < file.length - 1;
    const name = hasExt ? file.slice(0, dot) : file;
    const ext = hasExt ? file.slice(dot + 1) : ' ';
    if (!tree.has(ext)) tree.set(ext, new Map());
    const byDir = tree.get(ext);
    if (!byDir.has(dir)) byDir.set(dir, []);
    byDir.get(dir).push([name, buf]);
  }

  const treeChunks = [];
  const dataChunks = [];
  let dataOffset = 0;
  for (const [ext, byDir] of tree) {
    treeChunks.push(Buffer.from(ext, 'latin1'), Buffer.from([0]));
    for (const [dir, list] of byDir) {
      treeChunks.push(Buffer.from(dir, 'latin1'), Buffer.from([0]));
      for (const [name, blob] of list) {
        treeChunks.push(Buffer.from(name, 'latin1'), Buffer.from([0]));
        const meta = Buffer.alloc(18);
        meta.writeUInt32LE(zlib.crc32(blob) >>> 0, 0);
        meta.writeUInt16LE(0, 4); // PreloadBytes = 0
        meta.writeUInt16LE(0x7fff, 6); // Inline archive
        meta.writeUInt32LE(dataOffset, 8);
        meta.writeUInt32LE(blob.length, 12);
        meta.writeUInt16LE(0xffff, 16);
        treeChunks.push(meta);
        dataChunks.push(blob);
        dataOffset += blob.length;
      }
      treeChunks.push(Buffer.from([0]));
    }
    treeChunks.push(Buffer.from([0]));
  }
  treeChunks.push(Buffer.from([0]));

  const treeBuf = Buffer.concat(treeChunks);
  const dataBuf = Buffer.concat(dataChunks);
  const head = Buffer.alloc(28);
  head.writeUInt32LE(VPK_SIGNATURE, 0);
  head.writeUInt32LE(2, 4);
  head.writeUInt32LE(treeBuf.length, 8);
  head.writeUInt32LE(dataBuf.length, 12);
  head.writeUInt32LE(0, 16); // ArchiveMD5SectionSize = 0
  head.writeUInt32LE(48, 20); // OtherMD5SectionSize = 48
  head.writeUInt32LE(0, 24); // SignatureSectionSize = 0

  const md5 = (b) => crypto.createHash('md5').update(b).digest();
  const body = Buffer.concat([head, treeBuf, dataBuf, md5(treeBuf), md5(Buffer.alloc(0))]);
  return Buffer.concat([body, md5(body)]);
}
