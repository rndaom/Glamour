import { describe, expect, it } from 'vitest';
import {
  buildLayoutResource,
  buildScriptResource,
  buildStyleResource,
  decodeKv3,
  readResourceBlocks,
} from '../tools/lib/kv3.mjs';
import { parseVpkBuffer, readVpkFile, vpkWrite } from '../tools/lib/vpk.mjs';
import {
  HOST_PANEL_NAME,
  buildConfigScriptSource,
  patchHostLayoutScripts,
  synclockDrawerLayoutAst,
} from '../tools/build.mjs';

describe('Source 2 KV3 resource and VPK v2 compiler', () => {
  it('compiles .vxml_c, .vcss_c, .vjs_c and packs VPK v2 with ArchiveMD5SectionSize=0 and PreloadBytes=0', () => {
    const layoutBuf = buildLayoutResource('synclock_drawer', synclockDrawerLayoutAst());
    const layoutRes = readResourceBlocks(layoutBuf);
    expect(layoutRes.blocks.map((b: { type: string }) => b.type)).toEqual(['RED2', 'DATA', 'LaCo']);
    const decoded = decodeKv3(layoutRes.blocks[2].data);
    expect(decoded.m_AST.m_pRoot.eType).toBe('ROOT');

    const styleBuf = buildStyleResource('synclock_drawer', Buffer.from('#SynclockDrawer { width: 500px; }'));
    const styleRes = readResourceBlocks(styleBuf);
    expect(styleRes.blocks.map((b: { type: string }) => b.type)).toEqual(['RED2', 'DATA']);

    const scriptSrc = buildConfigScriptSource({
      bridgeUrl: 'https://synclock.example/bridge.html',
      port: 47821,
      token: 'abc',
    });
    const scriptBuf = buildScriptResource('synclock_config', Buffer.from(scriptSrc));
    const scriptRes = readResourceBlocks(scriptBuf);
    expect(scriptRes.blocks.map((b: { type: string }) => b.type)).toEqual(['RED2', 'DATA']);
    expect(scriptRes.blocks[1].data.toString('utf8')).toBe(scriptSrc);

    const vpkBuf = vpkWrite({
      'panorama/layout/synclock_drawer.vxml_c': layoutBuf,
      'panorama/styles/synclock_drawer.vcss_c': styleBuf,
      'panorama/scripts/synclock_config.vjs_c': scriptBuf,
    });

    // Verify VPK v2 header invariants required by Source 2 / Synclock
    expect(vpkBuf.readUInt32LE(0)).toBe(0x55aa1234);
    expect(vpkBuf.readUInt32LE(4)).toBe(2);
    expect(vpkBuf.readUInt32LE(16)).toBe(0); // ArchiveMD5SectionSize = 0

    const parsed = parseVpkBuffer(vpkBuf, 'test_dir.vpk');
    expect(parsed.entries.size).toBe(3);
    for (const entry of parsed.entries.values()) {
      expect(entry.preload.length).toBe(0);
      expect(entry.archiveIndex).toBe(0x7fff);
    }
    expect(readVpkFile(parsed, 'panorama/scripts/synclock_config.vjs_c')).toEqual(scriptBuf);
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
      'synclock_config',
      'synclock',
    ]);
    const blocks = readResourceBlocks(patched).blocks;
    const laco = blocks.find((b: { type: string }) => b.type === 'LaCo');
    expect(laco).toBeDefined();
    if (!laco) throw new Error('missing LaCo block');
    const ast = decodeKv3(laco.data).m_AST.m_pRoot;
    const scriptsNode = ast.vecChildren.find((c: { eType: string }) => c.eType === 'SCRIPTS');
    expect(scriptsNode.vecChildren.map((i: { child: { name: string } }) => i.child.name)).toEqual([
      'panorama/scripts/synclock_config.vjs',
      'panorama/scripts/synclock.vjs',
    ]);
  });
});
