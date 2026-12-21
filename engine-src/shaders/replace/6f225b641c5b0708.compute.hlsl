// Ported from VODKA v0.7.7 (b487da3), GPL-3.0-or-later.
// 6f225b641c5b0708, CS_TransmissionVolumetrics_Tiled_LocalLights.
// Same march, light masks and slice writes as the full grid, with one group per
// local entry from 1aa247ed3653b616. Keep all 64 lanes at the group meetings
// even if only one 32-lane half has work.
#define TV_TILED_LOCAL_LIGHTS
// Keep the shared setup, march, reductions and stores. Only the entry
// and descriptor fetches differ for the tiled dispatch.
#define main water_generic_main
#include "water_transmission.hlsli"
#undef main

// State::table_lists places a contiguous dword per 32-byte descriptor
// in the same scratch chunk. B offsets here include the tile-list slot
// at 0x40. Keep the raw/placed view decoding and all slot clamps.
void tiled_views(uint aBase, uint bBase)
{
    uint2 a0 = table_lists.Load2(aBase);
    rA_0 = raw(a0.x);
    rA_20 = raw(a0.y);
    rA_80 = raw(table_lists.Load(aBase + (0x80u >> 3)));
    rA_120 = raw(table_lists.Load(aBase + (0x120u >> 3)));
    rA_180 = raw(table_lists.Load(aBase + (0x180u >> 3)));
    uint4 a1e0 = table_lists.Load4(aBase + (0x1e0u >> 3));
    rA_1e0 = raw(a1e0.x);
    rA_200 = raw(a1e0.y);
    rA_220 = raw(a1e0.z);
    rA_240 = raw(a1e0.w);
    uint4 a980 = table_lists.Load4(aBase + (0x980u >> 3));
    cA_980 = cbv(a980.x);
    cA_9a0 = cbv(a980.y);
    cA_9c0 = cbv(a980.z);
    cA_9e0 = cbv(a980.w);

    sA_c0 = min(table_lists.Load(aBase + (0xc0u >> 3)), NULL_SLOT);
    uint2 a2c0 = min(table_lists.Load2(aBase + (0x2c0u >> 3)), NULL_SLOT);
    sA_2c0 = a2c0.x;
    sA_2e0 = a2c0.y;
    sA_3e0 = min(table_lists.Load(aBase + (0x3e0u >> 3)), NULL_SLOT);
    sA_440 = min(table_lists.Load(aBase + (0x440u >> 3)), NULL_SLOT);
    sA_4a0 = min(table_lists.Load(aBase + (0x4a0u >> 3)), NULL_SLOT);
    sA_4e0 = min(table_lists.Load(aBase + (0x4e0u >> 3)), NULL_SLOT);
    sA_5a0 = min(table_lists.Load(aBase + (0x5a0u >> 3)), NULL_SLOT);
    uint2 a660 = min(table_lists.Load2(aBase + (0x660u >> 3)), NULL_SLOT);
    sA_660 = a660.x;
    sA_680 = a660.y;
    sA_700 = min(table_lists.Load(aBase + (0x700u >> 3)), NULL_SLOT);
    sA_780 = min(table_lists.Load(aBase + (0x780u >> 3)), NULL_SLOT);
    sA_800 = min(table_lists.Load(aBase + (0x800u >> 3)), NULL_SLOT);
    uint4 a880 = min(table_lists.Load4(aBase + (0x880u >> 3)), NULL_SLOT);
    sA_880 = a880.x;
    sA_8a0 = a880.y;
    sA_8c0 = a880.z;
    sA_8e0 = a880.w;
    uint2 a900 = min(table_lists.Load2(aBase + (0x900u >> 3)), NULL_SLOT);
    sA_900 = a900.x;
    sA_920 = a900.y;

    rB_0 = raw(table_lists.Load(bBase));
    uint4 b60 = table_lists.Load4(bBase + (0x60u >> 3));
    rB_40 = raw(b60.x);
    sB_60 = min(b60.y, NULL_SLOT);
    sB_80 = min(b60.z, NULL_SLOT);
    sB_a0 = min(b60.w, NULL_SLOT);
    uint2 be0 = min(table_lists.Load2(bBase + (0xe0u >> 3)), NULL_SLOT);
    sB_c0 = be0.x;
    sB_e0 = be0.y;
    sB_140 = min(table_lists.Load(bBase + (0x160u >> 3)), NULL_SLOT);
    sB_1a0 = min(table_lists.Load(bBase + (0x1c0u >> 3)), NULL_SLOT);
    uint2 b200 = min(table_lists.Load2(bBase + (0x200u >> 3)), NULL_SLOT);
    sB_1e0 = b200.x;
    sB_200 = b200.y;
}

[numthreads(64, 1, 1)]
void main(uint3 gid : SV_GroupID, uint idx : SV_GroupIndex)
{
    uint lx = idx & 7u, ly = (idx >> 3u) & 7u;                    // console thread
    if (idx == 0u) g_count = 0u;
    GroupMemoryBarrierWithGroupSync();
    // Each host wave's own dword of the meetings: its number in the order the waves take one.
    uint first = 0u;
    if (WaveIsFirstLane()) InterlockedAdd(g_count, 1u, first);
    wave_id = WaveReadLaneFirst(first);
    wave_n = (64u + WaveGetLaneCount() - 1u) / WaveGetLaneCount();
    meet_set = 0u;

    tables = ud[1].xyz;
    uint bBase = (tables.y >> 5u) << 2u;
    uint2 outputs = min(table_lists.Load2(bBase + (0x260u >> 3)), NULL_SLOT);
    sB_240 = outputs.x;
    sB_260 = outputs.y;
    sB_1c0 = min(table_lists.Load(bBase + (0x1e0u >> 3)), NULL_SLOT);
    sB_160 = min(table_lists.Load(bBase + (0x180u >> 3)), NULL_SLOT);
    sB_100 = min(table_lists.Load(bBase + (0x120u >> 3)), NULL_SLOT);
    uint4 frameSlots = table_lists.Load4(bBase + (0x2a0u >> 3));
    cB_2c0 = cbv(frameSlots.z);
    Cbv frame = cB_2c0;

    // 0x30-0x8c. The list grows backwards. Its entries are pixel origins,
    // with x in the low 16 bits. Dword 8 is the base of a split dispatch.
    Buffer<float4> tiles = ResourceDescriptorHeap[min(table_lists.Load(bBase + (0x40u >> 3)), NULL_SLOT)];
    uint slot = cbv_u(frame, 0xbcu) - 1u - (gid.x + ud[2].x);
    uint origin = WaveReadLaneFirst(asuint(tiles.Load(int(min(slot, MAX_ELEMENT))).x));
    // Both offsets occupy the low three bits of their own half. Split
    // after insertion to avoid carrying both tile coordinates through the march.
    uint packed = (origin & 0xfff8fff8u) | lx | (ly << 16u);
    uint2 p = uint2(packed & 0xffffu, packed >> 16u);

    float4 dimensions = cbv_row(frame, 0x10u);
    bool live = p.x < uint(dimensions.x) && p.y < uint(dimensions.y);
    float2 uv;
    P float fx0 = float(p.x) + 0.5f;
    P float fy0 = float(p.y) + 0.5f;
    uv.x = fx0 * dimensions.z;
    uv.y = fy0 * dimensions.w;
    Texture2D<float4> t160 = ResourceDescriptorHeap[sB_160];
    Texture2D<float4> t100 = ResourceDescriptorHeap[sB_100];
    float4 g160 = t160.GatherRed(samp_a, uv);
    float4 g100 = t100.GatherRed(samp_a, uv);
    P float m18 = fmax_c(fmax_c(fmax_c(g160.x, g160.y), g160.z), g160.w);
    P float m19 = fmax_c(fmax_c(fmax_c(g100.x, g100.y), g100.z), g100.w);
    bool front = m18 > m19;                                       // 0x1b8: B+0x160 lies in front of B+0x100
    float4 g = front ? g160 : g100;                               // 0x1d8-0x1f0

    // 0x90-0x13c. Dword 6 selects the side of the depth comparison to write.
    bool selected = live && (front == (tables.z == 0u));
    bool dry = all(g == 0.0f);
    if (selected && dry) {
        RWTexture2D<float4> scatter = ResourceDescriptorHeap[sB_260];
        RWTexture2D<float4> transmittance = ResourceDescriptorHeap[sB_240];
        scatter[p] = 0.0f;
        transmittance[p] = float4(1.0f, 1.0f, 1.0f, 0.0f);
        // 0x1e4-0x1f4. Only the tiled pass also clears the depth target.
        RWTexture2D<float4> depth = ResourceDescriptorHeap[sB_1c0];
        depth[p] = 0.0f;
    }
    bool wet = selected && !dry;
    // Keep the single copy's meeting ahead of setup. If either wave
    // has a wet pixel, all 64 lanes must reach the later barriers.
    if (!group_any(wet)) return;

    cB_280 = cbv(frameSlots.x);
    cB_2a0 = cbv(frameSlots.y);
    cB_2e0 = cbv(frameSlots.w);
    tiled_views((tables.x >> 5u) << 2u, bBase);
    K = setup(p, uv, g160, g, m18, front);
    run_copy(wet, lx, ly);
}
