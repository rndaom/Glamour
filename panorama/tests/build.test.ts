import { describe, expect, it } from 'vitest';
import {
  buildLayoutResource,
  buildResource,
  buildScriptResource,
  buildStyleResource,
  decodeKv3,
  encodeKv3,
  lz4DecompressBlock,
  readResourceBlocks,
} from '../tools/lib/kv3.mjs';
import { parseVpkBuffer, readVpkFile, vpkWrite } from '../tools/lib/vpk.mjs';
import {
  HOST_PANEL_NAME,
  buildConfigScriptSource,
  buildGlamourPanorama,
  patchHostLayoutScripts,
  glamourDrawerLayoutAst,
} from '../tools/build.mjs';
import { fallbackPortraitSvg } from '../tools/preview/vtex.mjs';

describe('Source 2 KV3 resource and VPK v2 compiler', () => {
  it('compiles .vxml_c, .vcss_c, .vjs_c and packs VPK v2 with ArchiveMD5SectionSize=0 and PreloadBytes=0', () => {
    const layoutBuf = buildLayoutResource('glamour_drawer', glamourDrawerLayoutAst());
    const layoutRes = readResourceBlocks(layoutBuf);
    expect(layoutRes.blocks.map((b: { type: string }) => b.type)).toEqual(['RED2', 'DATA', 'LaCo']);
    const decoded = decodeKv3(layoutRes.blocks[2].data);
    expect(decoded.m_AST.m_pRoot.eType).toBe('ROOT');

    const styleBuf = buildStyleResource('glamour_drawer', Buffer.from('#GlamourDrawer { width: 500px; }'));
    const styleRes = readResourceBlocks(styleBuf);
    expect(styleRes.blocks.map((b: { type: string }) => b.type)).toEqual(['RED2', 'DATA']);

    const scriptSrc = buildConfigScriptSource({
      bridgeUrl: 'https://glamour.example/bridge.html',
      port: 47821,
      token: 'abc',
    });
    const scriptBuf = buildScriptResource('glamour_config', Buffer.from(scriptSrc));
    const scriptRes = readResourceBlocks(scriptBuf);
    expect(scriptRes.blocks.map((b: { type: string }) => b.type)).toEqual(['RED2', 'DATA']);
    expect(scriptRes.blocks[1].data.toString('utf8')).toBe(scriptSrc);

    const vpkBuf = vpkWrite({
      'panorama/layout/glamour_drawer.vxml_c': layoutBuf,
      'panorama/styles/glamour_drawer.vcss_c': styleBuf,
      'panorama/scripts/glamour_config.vjs_c': scriptBuf,
    });

    // Verify VPK v2 header invariants required by Source 2 / Glamour
    expect(vpkBuf.readUInt32LE(0)).toBe(0x55aa1234);
    expect(vpkBuf.readUInt32LE(4)).toBe(2);
    expect(vpkBuf.readUInt32LE(16)).toBe(0); // ArchiveMD5SectionSize = 0

    const parsed = parseVpkBuffer(vpkBuf, 'test_dir.vpk');
    expect(parsed.entries.size).toBe(3);
    for (const entry of parsed.entries.values()) {
      expect(entry.preload.length).toBe(0);
      expect(entry.archiveIndex).toBe(0x7fff);
    }
    expect(readVpkFile(parsed, 'panorama/scripts/glamour_config.vjs_c')).toEqual(scriptBuf);
  });

  it('patches a host layout with SCRIPTS includes while preserving its top panel and styles', () => {
    const fakeStockHost = buildLayoutResource('hud_personal_best', {
      eType: 'ROOT',
      vecChildren: [
        {
          eType: 'STYLES',
          vecChildren: [
            {
              eType: 'INCLUDE',
              child: { eType: 'REFERENCE_COMPILED', name: 'panorama/styles/citadel_base_styles.vcss' },
            },
          ],
        },
        {
          eType: 'PANEL',
          name: HOST_PANEL_NAME,
          vecChildren: [],
        },
      ],
    });

    const patched = patchHostLayoutScripts(fakeStockHost, HOST_PANEL_NAME, [
      'glamour_config',
      'glamour',
    ]);
    const blocks = readResourceBlocks(patched).blocks;
    const laco = blocks.find((b: { type: string }) => b.type === 'LaCo');
    expect(laco).toBeDefined();
    if (!laco) throw new Error('missing LaCo block');
    const ast = decodeKv3(laco.data).m_AST.m_pRoot;
    const scriptsNode = ast.vecChildren.find((c: { eType: string }) => c.eType === 'SCRIPTS');
    expect(scriptsNode.vecChildren.map((i: { child: { name: string } }) => i.child.name)).toEqual([
      'panorama/scripts/glamour_config.vjs',
      'panorama/scripts/glamour.vjs',
    ]);

    // Idempotency: patching an already-patched layout must NOT duplicate SCRIPTS entries.
    const patchedTwice = patchHostLayoutScripts(patched, HOST_PANEL_NAME, [
      'glamour_config',
      'glamour',
    ]);
    const laco2 = readResourceBlocks(patchedTwice).blocks.find(
      (b: { type: string }) => b.type === 'LaCo',
    );
    expect(laco2).toBeDefined();
    if (!laco2) throw new Error('missing LaCo block');
    const scriptsNode2 = decodeKv3(laco2.data).m_AST.m_pRoot.vecChildren.find(
      (c: { eType: string }) => c.eType === 'SCRIPTS',
    );
    expect(scriptsNode2.vecChildren.map((i: { child: { name: string } }) => i.child.name)).toEqual([
      'panorama/scripts/glamour_config.vjs',
      'panorama/scripts/glamour.vjs',
    ]);

    // Preserves non-default resourceVersion from stock resource header.
    const origBlocks = readResourceBlocks(fakeStockHost).blocks.map(
      (b: { type: string; data: Buffer }) => [b.type, b.data],
    );
    const version7Host = buildResource(7, origBlocks);
    const patchedV7 = patchHostLayoutScripts(version7Host, HOST_PANEL_NAME, [
      'glamour_config',
      'glamour',
    ]);
    expect(readResourceBlocks(patchedV7).resourceVersion).toBe(7);
  });

  it('round-trips KV3 f64/i64/u64 values, XML-escapes fallback SVG initials, and validates build --port', async () => {
    // Odd and even l4 counts verify 8-byte alignment before L8 in KV3 v5 buf2.
    const payloadOdd = {
      pi: ['f64', Math.PI],
      neg: ['i64', -9007199254740993n],
      big: ['u64', 18446744073709551615n],
      tag: 'odd',
    };
    const decodedOdd = decodeKv3(encodeKv3(payloadOdd));
    expect(decodedOdd).toEqual(payloadOdd);

    const payloadEven = {
      pi: ['f64', -0.125],
      neg: ['i64', 42n],
      big: ['u64', 99n],
      tag1: 'a',
      tag2: 'b',
    };
    const decodedEven = decodeKv3(encodeKv3(payloadEven));
    expect(decodedEven).toEqual(payloadEven);

    // Fallback SVG XML-escapes ampersands (e.g., "Mo & Krill" -> "M&amp;").
    const svg = fallbackPortraitSvg('Mo & Krill', 'krill');
    expect(svg).toContain('>M&amp;</text>');
    expect(svg).not.toContain('>M&</text>');

    // buildGlamourPanorama rejects invalid port numbers.
    await expect(
      buildGlamourPanorama({ noGame: true, port: Number.NaN }),
    ).rejects.toThrow(/Invalid --port/);
    await expect(
      buildGlamourPanorama({ noGame: true, port: 80 }),
    ).rejects.toThrow(/Invalid --port/);
    await expect(
      buildGlamourPanorama({ noGame: true, port: 70000 }),
    ).rejects.toThrow(/Invalid --port/);
    await expect(
      buildGlamourPanorama({ noGame: true, bridgeUrl: 'http://127.0.0.1:38471/bridge.html' }),
    ).rejects.toThrow(/Invalid --bridge-url/);

    // Decoupled port/token placeholders in buildConfigScriptSource
    const customPortOnly = buildConfigScriptSource({ port: 47821, token: '' });
    expect(customPortOnly).toContain('port: 47821');
    expect(customPortOnly).toContain('__GLAMOUR_TOKEN__');
    const customTokenOnly = buildConfigScriptSource({ token: 'tok99' });
    expect(customTokenOnly).toContain('__GLAMOUR_PORT__');
    expect(customTokenOnly).toContain('"tok99"');

    // LZ4 bounds check rejects zero/OOB back-reference offset
    expect(() => lz4DecompressBlock(Buffer.from([0x10, 0x41, 0x00, 0x00]), 8)).toThrow(
      /Invalid LZ4 back-reference offset/,
    );

    // parseVpkBuffer rejects truncated/unterminated directory strings instead of infinite looping
    const truncatedVpk = Buffer.alloc(32);
    truncatedVpk.writeUInt32LE(0x55aa1234, 0);
    truncatedVpk.writeUInt32LE(2, 4);
    truncatedVpk.writeUInt32LE(4, 8);
    truncatedVpk.fill(0x61, 28, 32); // no NUL terminator
    expect(() => parseVpkBuffer(truncatedVpk, 'truncated.vpk')).toThrow(/unterminated/);
  });

  it('round-trips extensionless, dotfile, and trailing-dot VPK paths and decodes KV3 type-25 aux BOOLEAN/STRING arrays', () => {
    const vpkBuf = vpkWrite({
      'docs/README': Buffer.from('extless'),
      'dir/.keep': Buffer.from('dotfile'),
      'dir/trailing.': Buffer.from('trailingdot'),
      'normal/file.txt': Buffer.from('normal'),
    });
    const parsed = parseVpkBuffer(vpkBuf, 'edge_paths_dir.vpk');
    expect(readVpkFile(parsed, 'docs/README')?.toString('utf8')).toBe('extless');
    expect(readVpkFile(parsed, 'dir/.keep')?.toString('utf8')).toBe('dotfile');
    expect(readVpkFile(parsed, 'dir/trailing.')?.toString('utf8')).toBe('trailingdot');
    expect(readVpkFile(parsed, 'normal/file.txt')?.toString('utf8')).toBe('normal');

    // Construct a minimal KV3 v5 blob with two ARRAY_TYPED_BYTE_LENGTH_AUX (25) fields:
    // flags: [true, false] (subtype BOOLEAN=2 stored in buf1 A1)
    // names: ["alpha", "beta"] (subtype STRING=6 stored in buf1 A4)
    const strings = ['flags', 'names', 'alpha', 'beta'];
    const strBlob = Buffer.concat(strings.map((s) => Buffer.from(`${s}\0`, 'utf8')));
    const auxBools = Buffer.from([1, 0]);
    const nb1 = strBlob.length + auxBools.length;
    const padTo4 = (4 - (nb1 % 4)) % 4;
    const a4 = Buffer.alloc(12); // [nstr=4, strIdx("alpha")=2, strIdx("beta")=3]
    a4.writeInt32LE(strings.length, 0);
    a4.writeInt32LE(2, 4);
    a4.writeInt32LE(3, 8);
    const buf1 = Buffer.concat([strBlob, auxBools, Buffer.alloc(padTo4), a4]);

    const objLens = Buffer.alloc(4);
    objLens.writeInt32LE(2, 0); // root object has 2 keys
    const l1 = Buffer.from([2, 2]); // array lengths for flags (2) and names (2)
    const l4Pad = Buffer.alloc(2); // align 4 + 2 = 6 -> 8
    const l4 = Buffer.alloc(8);
    l4.writeInt32LE(0, 0); // key "flags"
    l4.writeInt32LE(1, 4); // key "names"
    const types = Buffer.from([9, 25, 2, 25, 6]); // OBJECT, AUX_ARR(BOOLEAN), AUX_ARR(STRING)
    const trailer = Buffer.alloc(4);
    trailer.writeUInt32LE(0xffeedd00, 0);
    const buf2 = Buffer.concat([objLens, l1, l4Pad, l4, types, trailer]);

    const header = Buffer.alloc(4 + 16 + 4 + 4 + 2 + 2 + 23 * 4);
    let o = 0;
    header.writeUInt32LE(0x4b563305, o);
    o += 4; // KV3_MAGIC_V5
    o += 16; // format guid
    header.writeUInt32LE(0, o);
    o += 4; // comp = 0
    header.writeUInt16LE(0, o);
    o += 2; // compDict
    header.writeUInt16LE(0, o);
    o += 2; // compFrame
    const wI32 = (v: number) => {
      header.writeInt32LE(v, o);
      o += 4;
    };
    const wU16 = (v: number) => {
      header.writeUInt16LE(v, o);
      o += 2;
    };
    wI32(nb1); // nb1
    wI32(3); // nb4 (nstr + 2 aux string indices)
    wI32(0); // nb8
    wI32(types.length); // ntypes
    wU16(0); // nobj16
    wU16(0); // narr16
    wI32(0); // usize
    wI32(0); // csize
    wI32(0); // nblobs
    wI32(0); // blobbytes
    wI32(0); // nb2
    wI32(0); // szblk
    wI32(buf1.length); // u1
    wI32(buf1.length); // c1
    wI32(buf2.length); // u2
    wI32(buf2.length); // c2
    wI32(l1.length); // b1
    wI32(0); // b2
    wI32(2); // b4
    wI32(0); // b8
    wI32(0); // nnodes
    wI32(1); // nobj
    wI32(0); // narr
    wI32(0); // nelem

    const decoded = decodeKv3(Buffer.concat([header.subarray(0, o), buf1, buf2]));
    expect(decoded).toEqual({
      flags: [true, false],
      names: ['alpha', 'beta'],
    });
  });
});
