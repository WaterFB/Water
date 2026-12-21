// f0c91b4d2578f5bf, compute: CS_GenerateMaterialMasks
// Generates per-pixel material classification, specular normal+roughness, diffuse normal+roughness,
// half-res 2x2 quad bitmask, and GI/RT-reflection flags from the GBuffer + water/env buffers.
// #2 non-replaced every-frame compute shader (0.160 ms avg / 0.271 ms max, 28/33 windows).
//
// Promoted bindings: ud[1].z is rootConst0 and ud[1].w carries view biases.
// The .cbvs, .srvs, .tsrvs and .tuavs sidecars declare the registers below.
//
// Optimizations vs translated DXIL (4,508 IR insts, 121 raw loads, 29 tex ops, 340 selects, 418 branches):
// - Native [WaveSize(32)] [numthreads(64, 1, 1)]: eliminates Wave64 LDS emulation completely!
//   Every 2x2 Morton quad (lanes 4k..4k+3) lives inside one Wave32, so quad reduction uses native
//   WaveReadLaneAt(v, lane ^ 1) / WaveReadLaneAt(v, lane ^ 2) with zero barriers or groupshared memory.
// - Replaces two duplicated 27-branch matId switches with a single 32-entry MAT_FLAGS lookup table.
// - Reduce quad bits before material decode so inactive lanes can retire immediately, even
//   when an inactive top-left pixel has to write its neighbours' half-resolution mask.
// - Eliminates 100% dead tangent/ONB branches (matId 11/24/25, L994/L2588 tangents, L2717) and defers
//   bitangent cross(T, N) to the anisotropic bent-normal path (only when rtFlag && lobe==0 && bit2).
// - Collapses 3x duplicated planar-frustum + 8x duplicated RT stochastic acceptance blocks (~900 IR insts)
//   into one helper; short-circuits frustum plane loads unless envBuf[352] == 1.0.
// - Track only secondary-lobe presence. The secondary index is never stored.
// - Defers the 160-inst Fresnel/wet/underwater albedo darkening chain into the rare smooth non-RT branch
//   (`!rtFlag && specRoughAdj < 0.05 && (lobe == 0 || lobe == 3)`).
// - Defers the camera basis to the reflection test and water layers to smooth non-RT albedo.
// - The diffuse normal is built right after the material decode, so Ndiff and Nfuzz end there instead
//   of riding the lobe selection and RT acceptance.
//
// NaN guards: every normalize() of a lerp, cross or sum that can cancel to zero (eye/iris and wet
// blends, the anisotropic bent normal, the fuzz diffuse normal) uses safe_normalize: |v|^2 > 1e-12 or
// a fallback (Nbase where the vector is a surface normal, the default basis vector for eye tangents).
// The normals are written 12:12 octahedral, where NaN encoded silently as the (-1, -1) corner.

cbuffer UserData : register(b0, space0)
{
    uint4 ud[2];
};

cbuffer CbTile : register(b128, space1)
{
    uint4 cbTile_d[158];
};

cbuffer Cb5696 : register(b129, space1)
{
    uint4 cb5696_d[4];
};

cbuffer Cb5504 : register(b130, space1)
{
    uint4 cb5504_d[47];
};

cbuffer Cb5568 : register(b131, space1)
{
    uint4 cb5568_d[6];
};

cbuffer CbCam : register(b132, space1)
{
    uint4 cbCam_d[13];
};

ByteAddressBuffer camBuf : register(t128, space1);
ByteAddressBuffer matBuf : register(t129, space1);
ByteAddressBuffer envBuf : register(t130, space1);

ByteAddressBuffer eyeBuf        : register(t0,  space2);
ByteAddressBuffer b0            : register(t1,  space2);
ByteAddressBuffer b1            : register(t2,  space2);
ByteAddressBuffer b2            : register(t3,  space2);
Texture2D<float4> depthTex      : register(t4,  space2);
Texture2D<float4> tileMaskTex   : register(t5,  space2);
Texture2D<float4> gb0Tex        : register(t6,  space2);
Texture2D<float4> gb1Tex        : register(t7,  space2);
Texture2D<float4> waterMaskTex  : register(t8,  space2);
Texture2D<float4> altDepthTex   : register(t9,  space2);
Texture2D<float4> gbNormTex     : register(t10, space2);
Texture2D<float4> gbSpecTex     : register(t11, space2);
Texture2D<float4> gbMetaTex     : register(t12, space2);
Texture2D<float4> gbAuxTex      : register(t13, space2);
Texture2D<float4> gbExtTex      : register(t14, space2);
Texture2D<float4> wD0Tex        : register(t15, space2);
Texture2D<float4> wD1Tex        : register(t16, space2);
Buffer<float4>    bitBuf        : register(t17, space2);
Texture2D<float4> eyeMicroTex   : register(t18, space2);
Texture2D<float4> waterMask2Tex : register(t19, space2);

// Output textures: descriptor-table UAVs (`.tuavs`, space2), one per tab1 entry the
// program stores to (uavTab1_<byte offset of the entry>). The host binds the view the
// title's table names there, or a null UAV of the dimension when it holds none.
RWTexture2D<float4> uavTab1_32 : register(u0, space2);
RWTexture2D<float4> uavTab1_64 : register(u1, space2);
RWTexture2D<float4> uavTab1_96 : register(u2, space2);
RWTexture2D<float4> uavTab1_128 : register(u3, space2);
RWTexture2D<float4> uavTab1_160 : register(u4, space2);
RWTexture2D<float4> uavTab1_192 : register(u5, space2);
RWTexture2D<float4> uavTab1_224 : register(u6, space2);

SamplerState s0 : register(s0, space0);

static const uint RAW_MAX_OFFSET = 2147483584u;

static const uint MAT_FLAGS[32] = {
    0u, 1u, 4u, 2u, 64u, 16u, 128u, 8u,
    4096u, 512u, 16384u, 32768u, 98304u, 5u, 32769u, 98305u,
    3u, 4097u, 12u, 44u, 10u, 1058u, 1570u, 576u,
    32832u, 33280u, 135168u, 135184u, 262144u, 8224u, 0u, 0u
};

uint srv_bias(uint idx)
{
    return ((ud[1].w >> (idx << 1u)) & 3u) << 2u;
}

uint tsrv_bias(uint idx)
{
    return ((ud[1].w >> (30u - (idx << 1u))) & 3u) << 2u;
}

uint raw_off_dyn(uint base_off, uint off)
{
    return min(max(off, base_off + off), RAW_MAX_OFFSET);
}

// normalize(v) (same v * rsqrt(dot(v, v)) lowering) when v is not (near) zero, else the fallback.
float3 safe_normalize(float3 v, float3 fallback)
{
    float len2 = dot(v, v);
    return (len2 > 1e-12f) ? v * rsqrt(len2) : fallback;
}

float3 decode_oct_snorm2(float2 e)
{
    float nz = 1.0f - abs(e.x) - abs(e.y);
    float t  = saturate(-nz);
    float2 xy = e + select(e >= 0.0f, -t, t);
    return normalize(float3(xy, nz));
}

float3 decode_oct24(float3 rgb)
{
    uint3 n8 = uint3(255.0f * rgb);
    uint n24 = n8.x | (n8.y << 8u) | (n8.z << 16u);
    float2 e = mad(0.000488400517f, float2(n24 & 4095u, (n24 >> 12u) & 4095u), -1.0f);
    return decode_oct_snorm2(e);
}

uint pack_oct24(float3 n)
{
    float invL1 = 1.0f / (abs(n.x) + abs(n.y) + abs(n.z));
    float2 p = n.xy * invL1;
    float t  = saturate(-n.z * invL1);
    float2 o = p + select(p >= 0.0f, t, -t);
    uint2 u  = uint2(mad(2047.5f, o, 2047.5f));
    return (u.y << 12u) | u.x;
}

float3 oct24_rgb(uint p24)
{
    return float3(p24 & 255u, (p24 >> 8u) & 255u, (p24 >> 16u) & 255u) * 0.00392156886f;
}

void build_onb(float3 n, out float s, out float b1x, out float b2x, out float b2y)
{
    s = (n.z >= 0.0f) ? 1.0f : -1.0f;
    float inv = 1.0f / (s + n.z);
    b1x = mad((s * n.x) * n.x, inv, -1.0f);
    b2x = (inv * n.y) * n.x;
    b2y = mad(inv * n.y, n.y, -s);
}

float3 rot_onb_1bit(float3 n, float v, bool swapBit)
{
    float s, b1x, b2x, b2y;
    build_onb(n, s, b1x, b2x, b2y);
    float a  = 0.707106769f * v;
    float b  = sqrt(mad(-a, a, 1.0f));
    float c0 = swapBit ? b : a;
    float c1 = swapBit ? a : b;
    return float3(
        mad(b2x, c1, b1x * c0),
        mad(b2y, c1, (c0 * s) * b2x),
        mad(c1, n.y, c0 * (s * n.x)));
}

float3 ts_hemi_oct_to_world(float3 n, float2 g)
{
    float s, b1x, b2x, b2y;
    build_onb(n, s, b1x, b2x, b2y);
    float2 uv = mad(g, 2.0f, -1.0f);
    float x = (uv.x + uv.y) * 0.5f;
    float y = (uv.x - uv.y) * 0.5f;
    float z = 1.0f - abs(x) - abs(y);
    float3 ts = normalize(float3(x, y, z));
    return float3(
        mad(b1x, ts.x, mad(b2x, ts.y, ts.z * n.x)),
        mad(ts.x * s, b2x, mad(b2y, ts.y, ts.z * n.y)),
        mad(ts.z, n.z, mad(ts.x, s * n.x, ts.y * n.y)));
}

void unpack_1bit_coat(float v, out float coatW, out float coatF0)
{
    uint q1 = (uint)mad(1.99218738f, v, 0.00392156886f);
    coatW  = saturate(2.00787401f * mad(-0.501960814f, (float)q1, v));
    coatF0 = (q1 != 0u) ? 0.0799999982f : 0.0399999991f;
}

float decode_srgb5(uint c)
{
    float cf = (float)c;
    float x  = 0.0322580636f * cf;
    return (x > 0.0404499993f)
        ? exp2(2.4000001f * log2(mad(cf, 0.0305763651f, 0.0521327034f)))
        : (0.00249675405f * cf);
}

float3 decode_rgb555_srgb(uint p16)
{
    return float3(
        decode_srgb5(p16 & 31u),
        decode_srgb5((p16 >> 5u) & 31u),
        decode_srgb5((p16 >> 10u) & 31u));
}

float eval_ign(float2 coord, float frameF)
{
    float2 p = mad(5.58823776f, frameF, coord);
    return frac(52.9829178f * frac(mad(0.0671105608f, p.x, 0.00583714992f * p.y)));
}

bool eval_planar_frustum(
    uint envBias,
    float farPlane, float nearPlane, float depth, float3 ray)
{
    if (asfloat(envBuf.Load(envBias + 352u)) != 1.0f)
    {
        return false;
    }
    float linZ = (farPlane * nearPlane) / mad(farPlane - nearPlane, depth, nearPlane);
    float3 pos = ray * linZ;

    float3 p0n = asfloat(envBuf.Load3(envBias + 524u));
    float  p0d = asfloat(envBuf.Load(envBias + 540u));
    if (abs(dot(pos, p0n) + p0d) > 0.100000001f)
    {
        return false;
    }

    [unroll]
    for (uint i = 0u; i < 4u; ++i)
    {
        float4 pl = asfloat(envBuf.Load4(envBias + 756u + i * 16u));
        if (dot(pos, pl.xyz) + pl.w <= 0.0f)
        {
            return false;
        }
    }
    return true;
}

bool eval_rt_stochastic(
    uint frameIdx5504, float2 pCenter,
    bool gbufBit3, float3 V, float3 specN,
    float specRoughAdj, float roughCurve, float4 rtCurve)
{
    float ign = eval_ign(pCenter, (float)((frameIdx5504 & 7u) + 4u));
    float ndv = dot(V, specN);
    float2 sc = gbufBit3 ? rtCurve.xy : rtCurve.zw;
    float t1 = saturate(mad(ndv + specRoughAdj, sc.x, sc.y)) * roughCurve;
    float4 cb256 = asfloat(cb5504_d[16]);
    float2 c2 = gbufBit3 ? cb256.xy : cb256.zw;
    float t2 = saturate(mad(c2.x, specRoughAdj, c2.y));
    return max(t2, t1) > ign;
}

// The bundled binding contract includes both water layers, alternate depth
// and CbCam. Resolve their depth only for the final underwater albedo test.
float water_depth(uint2 pix, float depth, float rayZ, float nearPlane, float farPlane, uint envBias, bool altDepth)
{
    float depthWater = depth;
    if (altDepth)
    {
        depthWater = abs(altDepthTex.Load(int3(pix, 0)).x);
    }

    float camNegZ = asfloat(cbCam_d[12].z); // +192 .z

    float waterPlaneZ = asfloat(cbTile_d[147].x);
    if (waterPlaneZ == -1.0f)
    {
        waterPlaneZ = asfloat(cbTile_d[116].w); // +1856 .w
    }
    float fn = farPlane * nearPlane;
    float fmn = farPlane - nearPlane;
    float worldZOff = (fn / mad(fmn, depthWater, nearPlane)) * rayZ;

    float wD0 = wD0Tex.Load(int3(pix, 0)).x;
    float wD1 = wD1Tex.Load(int3(pix, 0)).x;

    float surfZ = -1000.0f;
    if ((wD0 > 0.0f) | (wD1 > 0.0f))
    {
        if (wD1 > wD0)
        {
            surfZ = asfloat(envBuf.Load(envBias + 880u));
        }
        else
        {
            float lz = fn / mad(fmn, wD0, nearPlane);
            surfZ = mad(lz, rayZ, -camNegZ);
        }
    }
    float refZ = (surfZ != -1000.0f) ? surfZ : waterPlaneZ;
    return max((camNegZ - worldZOff) + refZ, 9.99999975e-05f);
}

[WaveSize(32)]
[numthreads(64, 1, 1)]
void main(uint3 gid : SV_GroupID, uint tid : SV_GroupIndex)
{
    // 8x8 Morton Z-order decode: every 4 contiguous lanes (4k..4k+3) form one 2x2 pixel quad.
    const uint localX = (tid & 1u) | ((tid >> 1u) & 2u) | ((tid >> 2u) & 4u);
    const uint localY = ((tid >> 1u) & 1u) | ((tid >> 2u) & 2u) | ((tid >> 3u) & 4u);
    const uint2 pix = (gid.xy << 3u) + uint2(localX, localY);

    uint tileMaskEnable = cbTile_d[157].z; // +2512 .z

    float depth = depthTex.Load(int3(pix, 0)).x;

    bool tileSkip = false;
    if (tileMaskEnable != 0u)
    {
        // Each aligned 8x8 group lies wholly inside one 16x16 mask texel.
        uint tile = asuint(tileMaskTex.Load(int3(gid.xy >> 1u, 0)).x);
        tileSkip = WaveReadLaneFirst(tile) != 0u;
    }

    const uint camBias = srv_bias(0u);

    const bool active = (depth != 0.0f) & !tileSkip;
    if (!active)
    {
        float2 vpWH = asfloat(camBuf.Load2(camBias + 68u));
        uint2 clampedPix = uint2(min(float2(pix), vpWH - 1.0f));
        RWTexture2D<float4> outMatClass = uavTab1_64;
        RWTexture2D<float4> outGiFlags  = uavTab1_192;
        outMatClass[pix] = 1.0f;
        RWTexture2D<float4> outClr224 = uavTab1_224;
        RWTexture2D<float4> outClr128 = uavTab1_128;
        outClr224[clampedPix] = 0.0f;
        outClr128[clampedPix] = 0.0f;
        outGiFlags[pix] = 0.0f;
    }

    if (WaveActiveAllTrue(!active))
    {
        return;
    }

    // Later flag edits only touch bits 0, 2, 4 and 11. Bits 7 and 10 are already
    // final here. Pack the store predicate above the four 2-bit payloads.
    float4 gb0 = 0.0f;
    uint gbMetaY = 0u;
    uint matId = 0u;
    uint matFlags = 0u;
    uint quad = 0u;
    if (active)
    {
        gb0 = gb0Tex.Load(int3(pix, 0));
        gbMetaY = asuint(gbMetaTex.Load(int3(pix, 0)).y);
        matId = ((uint)(255.0f * gb0.w)) & 31u;
        matFlags = MAT_FLAGS[matId];
        uint bits = (((matFlags >> 6u) & 2u) | ((matFlags >> 10u) & 1u)) ^ 1u;
        quad = (bits << ((tid & 3u) * 2u)) | (((gbMetaY & 3u) == 1u) ? 256u : 0u);
    }
    uint lane = WaveGetLaneIndex();
    quad |= WaveReadLaneAt(quad, lane ^ 1u);
    quad |= WaveReadLaneAt(quad, lane ^ 2u);
    if (((quad & 256u) != 0u) & ((tid & 3u) == 0u))
    {
        uavTab1_32[pix >> 1u] = asfloat(quad & 255u);
    }
    if (!active)
    {
        return;
    }

    // Values shared between material decode and reflection classification.
    const uint matBias = srv_bias(1u);
    const uint envBias = srv_bias(2u);
    // Only the iris path sets bit 11. No downstream test reads it, so
    // there is no need to clear it again on partially masked eyes.
    uint flags = matFlags;
    uint rtState = 0u;
    float3 specN;
    float3 Nbase = float3(0.0f, 0.0f, 1.0f);
    float3 Ncoat = float3(0.0f, 0.0f, 1.0f);
    float3 Nwet  = float3(0.0f, 0.0f, 1.0f);
    float3 Ndiff = float3(0.0f, 0.0f, 1.0f);
    float3 Tvec  = float3(0.0f, 0.0f, 1.0f);
    float3 baseColor = float3(0.0f, 0.0f, 0.0f);
    float3 sssEff = float3(1.0f, 1.0f, 1.0f);

    float roughBias = 0.0f;
    float rMainOrCar = 0.0f;
    float rSss = 0.0f;
    float rCoat = 0.0f;
    float rWet = 0.0f;
    float wetRaw_out = 0.0f;
    float wetEff = 0.0f;
    float auxInvY = 0.0f;
    float coatWEff = 0.0f;
    float coatF0 = 0.0399999991f;
    float anisoClamped = 0.0f;
    uint lobe0 = 0u;
    bool hasSecLobe = false;

    {
        float wetThresh = f16tof32(matBuf.Load(matBias + 504u) >> 16u);
        float wetScale = 1.0f / (0.503921568f - wetThresh);
        wetScale = select(isinf(wetScale), abs(wetScale), wetScale);

        float4 gb1 = gb1Tex.Load(int3(pix, 0));

        float wetRaw = 1.0f - gb1.w;
        float wetMask = saturate(wetScale * wetRaw);

        // Water/environment classification mask & outMatClass write.
        uint2 maskDim = envBuf.Load2(envBias + 900u);
        uint2 maskCoord = uint2(min(maskDim.x - 1u, pix.x), min(maskDim.y - 1u, pix.y >> 4u));

        uint waterWord = asuint(waterMaskTex.Load(int3(maskCoord, 0)).x);
        bool waterMaskBit = (waterWord & (1u << (pix.y & 15u))) != 0u;

        bool rtEnable = cb5504_d[31].w != 0u;
        bool rtFilterMode = cb5504_d[43].z != 0u;
        bool skipWaterRT = false;
        // Consume both coordinates and the bit here, before material decode. Bit 10
        // and foliage are already final and never take the stochastic RT path.
        [branch]
        if (waterMaskBit && rtEnable && rtFilterMode &&
            (matFlags & (1024u | 128u)) == 0u && (gbMetaY & 7u) != 3u)
        {
            uint w2 = asuint(waterMask2Tex.Load(int3(maskCoord, 0)).x);
            skipWaterRT = (w2 & (1u << (pix.y & 15u))) == 0u;
        }

        // One byte each for G-buffer metadata (only bits 0..3 are read),
        // material ID, water predicates and RT mode. Decode at point of use.
        rtState = pack_u8(uint4(gbMetaY, matId, uint(waterMaskBit) | (uint(skipWaterRT) << 1u),
                                 uint(rtFilterMode) | (uint(rtEnable) << 1u)));

        uint flags5696 = cb5696_d[3].w; // +48 .w

        uint matClass = matId;
        if ((flags5696 & 2u) != 0u)
        {
            float2 env = asfloat(envBuf.Load2(envBias + 1608u));
            bool envFlag = (env.x < 0.999000013f) | (env.y > 0.00100000005f);
            uint addOff = select(waterMaskBit, 60u,
                select((wetMask > 0.0f) | (((matFlags >> 10u) & 1u) != 0u), 30u,
                select(envFlag, 90u, 0u)));
            matClass = matId + addOff;
        }
        RWTexture2D<float4> outMatClass = uavTab1_64;
        outMatClass[pix] = (float)matClass * 1.52590219e-05f;

        float4 gbNorm = gbNormTex.Load(int3(pix, 0));
        float4 gbSpec = gbSpecTex.Load(int3(pix, 0));
        float4 gbAux = 0.0f;
        // Both auxiliary and extension textures are dead on base materials.
        float4 gbExt = 0.0f;
        [branch]
        if ((matFlags & (1u | 4u | 8u | 128u | 1024u | 8192u)) != 0u)
        {
            gbAux = gbAuxTex.Load(int3(pix, 0));
            gbExt = gbExtTex.Load(int3(pix, 0));
        }

        uint gbufType = gbMetaY & 7u;
        bool isType2 = (gbufType == 2u);

        float3 baseAlb = (gbSpec.xyz * gbSpec.xyz) * (2.0f - gbSpec.xyz);
        float  rough0  = 1.0f - gbNorm.x;
        float3 N       = decode_oct24(gbNorm.yzw);
        Nwet           = decode_oct24(gb1.xyz);
        auxInvY        = 1.0f - gbAux.y;

        // Material unpacker (unified replacement for L848..L2659).
        baseColor           = baseAlb;
        Nbase               = N;
        Ncoat               = N;
        Ndiff               = N;
        wetRaw_out          = wetRaw;
        float  coatRough    = 0.0f;
        float  aniso        = 0.0f;
        float  coatW        = 0.0f;
        float  sssRough     = 0.0f;
        float  carRough     = 0.0f;
        float3 sssRgb       = float3(0.0f, 0.0f, 0.0f);

        if ((matFlags & 128u) != 0u)
        {
            // Foliage / hair-card (matId 6; tangent is dead since bit 2 == 0).
            // Foliage always keeps rtFlag, so the albedo test is unreachable.
            float3 Nfuzz = decode_oct_snorm2(mad(gbExt.zw, 2.0f, -1.0f));
            Ndiff = (gbufType == 5u) ? safe_normalize(mad(0.99000001f, Nbase, Nfuzz), Nbase) : Nfuzz;
        }
        else if ((matFlags & 9216u) != 0u)
        {
            // Eye / wet-decal / car-paint paths (matId 21, 22, 29).
            // Eye records always set bit 10, so only cars need the per-pixel bit.
            uint pixBit = 0u;
            uint blendFlag = 0u;
            float blendWetW = 0.0f;
            float irisMask = 0.0f;

            if ((matFlags & 8192u) == 0u)
            {
                // Eye / iris (matId 21, 22: bit 10 set).
                uint extR = (uint)(255.0f * gbExt.x);
                uint extG = (uint)(255.0f * gbExt.y);
                uint auxR = (uint)(255.0f * gbAux.x);
                uint eyeIdx = ((extG << 8u) & 1792u) | extR;
                blendFlag = (auxR >> 6u) & 1u;
                irisMask  = ((extG & 8u) == 0u) ? gbExt.z : 0.0f;
                auxInvY   = 1.0f - gbSpec.w;
                blendWetW = wetRaw;

                float3 eyeT = float3(1.0f, 0.0f, 0.0f);
                float3 eyeB = float3(0.0f, 1.0f, 0.0f);
                float3 eyeN = float3(0.0f, 0.0f, 1.0f);
                float3 Neye = N;

                float4 cb48 = asfloat(cb5568_d[3]);
                if (eyeIdx != 2047u)
                {
                    uint eyeBase = tsrv_bias(0u);
                    // The 32-byte stride leaves room for the 12-byte bias
                    // and second offset without wrapping. Keep the upper clamp.
                    uint eOff = eyeIdx * 32u;
                    float3 eye0 = asfloat(eyeBuf.Load3(min(eyeBase + eOff, RAW_MAX_OFFSET)));
                    float3 eye1 = asfloat(eyeBuf.Load3(min(eyeBase + eOff + 12u, RAW_MAX_OFFSET)));
                    eyeN = eye1;
                    eyeT = safe_normalize(eye0 - eye1 * dot(eye0, eye1), float3(1.0f, 0.0f, 0.0f));
                    eyeB = safe_normalize(cross(eye0, eye1), float3(0.0f, 1.0f, 0.0f));

                    if (gbExt.z < 1.0f)
                    {
                        float2 s = mad(eyeMicroTex.SampleLevel(s0, gbSpec.yz * cb48.w, 0.0f).xy, 2.0f, -1.0f);
                        float3 perturb = (cb48.z * s.x) * eyeT + (cb48.z * s.y) * eyeB;
                        Neye = safe_normalize(mad(perturb, 1.0f - gbExt.z, N), N);
                    }
                }

                Nwet       = safe_normalize(lerp(Neye, Nwet, wetRaw), Nbase);
                wetRaw_out = lerp(cb48.x, cb48.y, wetRaw);
                coatW      = 1.0f;
                coatRough  = rough0;
                Ncoat      = Neye;

                if ((irisMask > 0.0196078438f) & (eyeIdx != 2047u))
                {
                    float2 dir2 = mad(gbSpec.yz, 2.0f, -1.0f);
                    float3 radial = safe_normalize(eyeT * dir2.x + eyeB * dir2.y, eyeT);
                    float3 cb80 = asfloat(cb5568_d[5].xyz);
                    float rPow = exp2(cb80.z * log2(saturate(cb80.x * length(dir2))));
                    float3 w = cb80.y * (-radial - eyeN);
                    float3 irisN = safe_normalize(mad(-rPow, w, w + eyeN), Nbase);
                    float3 blendedN = safe_normalize(lerp(N, irisN, irisMask), Nbase);
                    float3 negRad = -radial;
                    Tvec   = safe_normalize(negRad - irisN * dot(negRad, irisN), eyeT);
                    float4 cb64 = asfloat(cb5568_d[4]);
                    flags  = matFlags | 2053u;
                    rough0 = cb64.x;
                    aniso  = cb64.y;
                    Nbase  = blendedN;
                    Ndiff  = blendedN;

                    // Bit 11 (2048) is set -> apply L2478 iris albedo tint.
                    float lum = dot(gb0.xyz, float3(0.212500006f, 0.715399981f, 0.0720999986f));
                    float lumMask = saturate(333.333344f * (lum - 0.00200000009f));
                    baseColor = lerp(baseAlb.rrr, gb0.xyz, cb64.z * irisMask) * lumMask;
                }
                else
                {
                    flags     = matFlags | 1u;
                    Nbase     = Neye;
                    Ndiff     = N;
                    baseColor = baseAlb.rrr;
                }
            }
            else
            {
                // Car / bit 13 path (matId 29).
                float vpWidth = asfloat(camBuf.Load(camBias + 68u));
                uint pixIdx = (uint)mad(vpWidth, (float)pix.y, (float)pix.x);
                pixBit = asuint(bitBuf[pixIdx >> 5u].x) & (1u << (pixIdx & 31u));
                uint extRBit7 = ((uint)(255.0f * gbExt.x)) & 128u;
                blendFlag = ((extRBit7 | pixBit) != 0u) ? ((((uint)(255.0f * gbAux.x)) >> 6u) & 1u) : 0u;

                uint aux16 = ((uint)(255.0f * gbAux.z)) | (((uint)(255.0f * gbAux.w)) << 8u);
                float carLerp = 0.0f;
                if (((gbMetaY & 3u) == 1u) & (aux16 != 65535u))
                {
                    uint b0Base = tsrv_bias(1u);
                    uint w0 = b0.Load(raw_off_dyn(b0Base, aux16 * 48u + 28u)) >> 16u;
                    uint b1Base = tsrv_bias(2u);
                    // w0 is 16-bit and the SRV bias is at most 12 bytes.
                    uint w1 = b1.Load(b1Base + w0 * 416u + 356u);
                    uint b2Base = tsrv_bias(3u);
                    carLerp = asfloat(b2.Load(raw_off_dyn(b2Base, w1 * 60u + 52u)));
                }

                carRough = lerp(rough0, gbExt.y, carLerp);
                auxInvY  = 1.0f - gbSpec.w;
                flags    = matFlags | 16u;

                if (pixBit != 0u)
                {
                    float cb48y = asfloat(cb5568_d[3].y);
                    wetRaw_out = cb48y * wetRaw;
                    Nwet       = safe_normalize(lerp(N, Nwet, wetRaw), Nbase);
                    blendWetW  = wetRaw;
                }
            }

            if ((((flags & 1024u) | pixBit) != 0u) & (blendFlag != 0u))
            {
                Ndiff = safe_normalize(lerp(Ndiff, Nwet, blendWetW), Nbase);
                Nbase = safe_normalize(lerp(Nbase, Nwet, blendWetW), Nbase);
            }
        }
        else if ((matFlags & 1u) != 0u)
        {
            // Clearcoat. Materials 13, 15, 16 and 17 share one tangent-space
            // normal transform. Material 14 uses the base normal.
            if (matId == 1u)
            {
                Ncoat = decode_oct24(gbExt.yzw);
            }
            else if (matId != 14u)
            {
                Ncoat = ts_hemi_oct_to_world(N, gbExt.zw);
            }

            if (matId == 15u || matId == 16u)
            {
                uint u8 = (uint)(255.0f * gbSpec.w);
                coatW     = (float)(u8 & 15u) * 0.0666666701f;
                coatRough = (float)((u8 >> 4u) & 15u) * 0.0666666701f;
                uint q = matId == 15u ? (uint)(255.0f * gbExt.y)
                                     : (uint)mad(1.99218738f, gbExt.y, 0.00392156886f);
                coatF0 = q != 0u ? 0.0799999982f : 0.0399999991f;
            }
            else
            {
                unpack_1bit_coat(gbSpec.w, coatW, coatF0);
                coatRough = select(matId == 1u, gbExt.x, select(matId == 14u, gbExt.w, gbExt.y));
            }

            if (matId == 13u)
            {
                uint q2 = (uint)mad(3.98437476f, gbExt.x, 0.00392156886f);
                float rem2 = saturate(4.04761887f * mad(-0.250980407f, (float)q2, gbExt.x));
                Tvec = rot_onb_1bit(N, rem2, (q2 & 1u) != 0u);
                aniso = (q2 & 2u) ? -0.800000012f : 0.800000012f;
            }
        }
        else
        {
            // Includes the SSS paths (18..20) and the general fallback.
            // Material 24 has neither a specular flag update nor a live tangent.
            if ((matFlags != 0u) & (matId != 24u) & ((matFlags & (4096u | 16912u)) == 0u) & (gbSpec.w > 0.0f))
            {
                flags |= 16u;
            }
            if ((matFlags & 4u) != 0u)
            {
                // Anisotropic (2, 18, 19).
                uint q1 = (uint)mad(1.99218738f, gbExt.y, 0.00392156886f);
                aniso = mad(saturate(2.00787401f * mad(-0.501960814f, (float)q1, gbExt.y)), 2.0f, -1.0f);
                Tvec  = rot_onb_1bit(N, gbExt.x, (q1 & 1u) != 0u);
            }
            if ((matFlags & 12u) == 12u)
            {
                uint p16 = (((uint)(255.0f * gbExt.w)) << 8u) + (uint)(255.0f * gbExt.z);
                sssRgb   = decode_rgb555_srgb(p16);
                // The material table ends at bit 18. Carry the SSS desaturation
                // predicate in the same word through the reflection test.
                flags |= select(p16 > 32767u, 1u << 19u, 0u);
                if ((matFlags & 32u) == 0u)
                {
                    sssRough = asfloat(matBuf.Load(matBias + 316u));
                }
                else
                {
                    sssRough  = gbSpec.y;
                    baseColor = baseAlb.rrr;
                }
            }
            else if (matId == 20u)
            {
                sssRgb = sqrt(gb0.xyz) * gbExt.w;
            }
            else if (matId == 7u)
            {
                sssRgb   = gbExt.xyz;
                sssRough = gbExt.w;
            }
        }

        uint diffOct = pack_oct24(Ndiff);

        // Post-material roughness, wetness, coat, and stochastic lobe selection (L2660..L3066).
        float wetMask2 = saturate(wetScale * wetRaw_out);

        bool hasBit10 = ((flags >> 10u) & 1u) != 0u;
        bool hasBit0  = (flags & 1u) != 0u;
        // The masked depth has a positive floor (max also handles NaN).
        // Its complement suffices for both dry-surface tests here.
        bool notUnderwater = !waterMaskBit;

        wetEff = hasBit10 ? (wetMask2 * auxInvY) : wetMask2;
        coatWEff = hasBit0 ? (coatW * auxInvY) : 0.0f;
        bool hasWet = (wetEff > 0.0f);

        // Pick the lobe before evaluating roughness so only the chosen normal survives.
        uint frame1520 = envBuf.Load(envBias + 1520u);
        // Dispatch dimensions cap each coordinate at 65535 * 8 - 1.
        // A signed conversion keeps these floats local to the lobe test.
        float ignLobe = eval_ign(float2(int2(pix)), (float)((frame1520 + 18u) & 63u));

        bool wetPick = hasWet & ((ignLobe < saturate(5.0f * wetEff)) | hasBit10);
        // IGN is nonnegative, and coatWEff is zero without bit 0.
        bool coatPick = !hasBit10 & (ignLobe < saturate(coatWEff + coatWEff));
        bool primaryWet = select(isType2, coatPick & hasWet, wetPick);
        specN = select(primaryWet, Nwet, select(coatPick, Ncoat, Nbase));

        anisoClamped = clamp(aniso, -0.949999988f, 0.949999988f) * auxInvY;
        bool hasBit3  = ((flags >> 3u) & 1u) != 0u;
        sssEff = hasBit3 ? (sssRgb * auxInvY) : float3(1.0f, 1.0f, 1.0f);
        if (notUnderwater && hasBit3)
        {
            sssEff *= (1.0f - wetEff);
        }

        bool hasSss = ((flags & 8u) != 0u) & any(sssEff > 0.0f);
        lobe0 = select(primaryWet, 3u, select(coatPick, 2u, select(hasSss & !wetPick, 1u, 0u)));
        hasSecLobe = wetPick | coatPick | hasSss;

        roughBias = asfloat(cb5504_d[26].x);
        float r0 = saturate(roughBias + rough0);
        float r1 = saturate(roughBias + coatRough);

        float rBase = 0.0f;
        rSss = 0.0f;
        if ((flags & 16384u) == 0u)
        {
            rBase = r0;
            if ((flags & 8u) == 0u)
            {
                if ((flags & 9344u) == 0u)
                {
                    float3 env1588 = asfloat(envBuf.Load3(envBias + 1588u));
                    float t = saturate(env1588.x + r0);
                    rBase = lerp(t, env1588.y, env1588.z);
                }
            }
            else
            {
                float rOther;
                if (((flags >> 1u) & 1u) != 0u)
                {
                    rSss   = asfloat(matBuf.Load(matBias + 312u));
                    rOther = r0;
                }
                else
                {
                    rSss   = r0;
                    rOther = sssRough;
                }
                if (notUnderwater)
                {
                    uint  p448 = matBuf.Load(matBias + 448u);
                    float p428 = asfloat(matBuf.Load(matBias + 428u));
                    float lo   = f16tof32(p448);
                    float hi   = f16tof32(p448 >> 16u);
                    float inv  = 1.0f / (hi - lo);
                    inv = select(isinf(inv), abs(inv), inv);
                    float t = saturate(inv * (wetEff - lo));
                    rOther  = 1.0f - min(0.899999976f, mad(p428, t, 1.0f - rOther));
                }
                rBase = lerp(rSss, rOther, auxInvY);
            }
        }

        float rMain = hasBit0 ? lerp(rBase, max(rBase, r1), coatWEff) : rBase;
        rCoat = hasBit0 ? r1 : 0.0f;
        rMainOrCar = (((flags >> 13u) & 1u) != 0u) ? carRough : rMain;

        float diffW = (float)(((uint)(127.0f * rMainOrCar)) | (flags & 128u)) * 0.00392156886f;
        RWTexture2D<float4> outDiffNR = uavTab1_160;
        outDiffNR[pix] = float4(oct24_rgb(diffOct), diffW);

        rWet = 0.0f;
        if (!hasBit10 & primaryWet)
        {
            if ((flags & 128u) != 0u)
            {
                rWet = mad(-0.399999976f, wetEff, 1.0f);
            }
            else if ((flags & 8192u) != 0u)
            {
                float c16w = asfloat(cb5568_d[1].w);
                float c32x = asfloat(cb5568_d[2].x);
                float cw = c32x * wetEff;
                rWet = lerp(rMain, c16w, saturate(cw * cw));
            }
            else
            {
                rWet = mad(rMain, -(wetEff * wetEff), rMain);
            }
        }
    }

    // Select specular lobe roughness (L3343..L3428).
    float  specR = select(lobe0 == 1u, rSss, select(lobe0 == 2u, rCoat, select(lobe0 == 3u, rWet, rMainOrCar)));

    float specRough0 = saturate(roughBias + specR);
    float specRoughAdj = select((lobe0 == 3u) & (wetRaw_out < 0.5f),
        saturate(0.909090877f * (specRough0 + 0.100000001f)),
        specRough0);

    // Keep the camera basis, ray and stochastic inputs out of the material paths.
    float2 invWH = asfloat(camBuf.Load2(camBias + 76u));
    float2 pCenter = float2(pix) + 0.5f;
    float2 ndc = float2(
        mad(2.0f * pCenter.x, invWH.x, -1.0f),
        mad(-2.0f * pCenter.y, invWH.y, 1.0f));
    float4 cam16 = asfloat(camBuf.Load4(camBias + 16u));
    float4 cam32 = asfloat(camBuf.Load4(camBias + 32u));
    float3 cam48 = asfloat(camBuf.Load3(camBias + 48u));
    float3 ray = float3(
        mad(cam16.x, ndc.x, mad(ndc.y, cam16.y, cam16.z)),
        mad(cam16.w, ndc.x, mad(ndc.y, cam32.x, cam32.y)),
        mad(cam32.z, ndc.x, mad(ndc.y, cam32.w, cam48.x)));
    float3 V = -normalize(ray);

    uint gbufType = rtState & 7u;
    bool skipWaterRT = (rtState & 0x20000u) != 0u;
    bool rtFilterMode = (rtState & 0x1000000u) != 0u;
    bool rtEnable = (rtState & 0x2000000u) != 0u;

    uint4 frameParams = cb5504_d[24];

    // Unified RT reflection acceptance test (replaces 3x frustum + 8x stochastic blocks in L3419..L4242).
    bool rtFlag = true;
    if (rtEnable)
    {
        if ((flags & 1024u) != 0u)
        {
            rtFlag = false;
        }
        else if (((flags & 128u) == 0u) & (lobe0 != 1u))
        {
            bool needEval = !rtFilterMode || (!skipWaterRT && gbufType != 3u &&
                !(gbufType == 4u && (flags & 16u) != 0u && specRoughAdj > 0.0f));
            if (needEval)
            {
                if (!((gbufType == 6u) && eval_planar_frustum(envBias, cam48.z, cam48.y, depth, ray)))
                {
                    bool gbufBit3 = (rtState & 8u) != 0u;
                    bool isType2 = gbufType == 2u;
                    float4 cb736 = asfloat(cb5504_d[46]);
                    float2 rc = isType2 ? cb736.zw : cb736.xy;
                    float roughCurve = saturate(mad(rc.x, specRoughAdj, rc.y));

                    float4 rtCurve = asfloat((lobe0 == 3u) ? cb5504_d[12] : cb5504_d[19]);
                    rtFlag = eval_rt_stochastic(
                        frameParams.x, pCenter,
                        gbufBit3, V, specN, specRoughAdj, roughCurve, rtCurve);
                }
            }
        }
    }

    // For the base lobe specN is Nbase, including the safe-normalize fallback.
    if (rtFlag & (lobe0 == 0u) & ((flags & 4u) != 0u))
    {
        float3 A = (anisoClamped < 0.0f) ? Tvec : safe_normalize(cross(Tvec, specN), specN);
        float3 bent = cross(cross(A, V), A);
        float r2 = specRough0 * specRough0;
        float bendW = saturate(5.0f * (r2 * r2)) * abs(anisoClamped);
        specN = safe_normalize(lerp(specN, bent, bendW), specN);
    }

    // Write outSpecNormRough (tab1+96).
    RWTexture2D<float4> outSpecNR = uavTab1_96;
    outSpecNR[pix] = float4(oct24_rgb(pack_oct24(specN)), specRough0);

    // Pack and write outGiFlags (tab1+192).
    uint giFlags = (lobe0 << 4u) | (hasSecLobe ? 8u : 0u);
    if (rtFlag)
    {
        giFlags |= 4u;
    }
    else
    {
        uint rtMatId = (rtState >> 8u) & 31u;
        uint mEff  = (ud[1].z == 1u) ? 30u : rtMatId;
        uint mTest = (((flags & 4u) != 0u) & (lobe0 == 0u)) ? mEff : 0u;
        uint low2  = ((mTest == 2u) | (mTest == 30u)) ? 2u : ((mTest == 13u) ? 3u : 1u);
        giFlags   |= low2;

        // Deferred Fresnel/wet/underwater albedo darkening (only needed for mirror-smooth non-RT flag bit 7).
        if ((specRoughAdj < 0.0500000007f) & ((lobe0 - 1u) > 1u))
        {
            float3 alb = baseColor;
            if ((flags & 12u) == 12u)
            {
                float3 c = saturate(25.0f * sssEff * alb);
                if ((flags & (1u << 19u)) != 0u)
                {
                    float lum = dot(c, float3(0.212500006f, 0.715399981f, 0.0720999986f));
                    float desat = asfloat(matBuf.Load(matBias + 320u));
                    c = lerp(c, lum, desat);
                }
                float w = auxInvY;
                if ((flags & 9248u) == 32u)
                {
                    float s = saturate(33.3333359f * max(sssEff.x, max(sssEff.y, sssEff.z)));
                    w = (s * s) * auxInvY * mad(-2.0f, s, 3.0f);
                }
                alb = lerp(alb, c, w);
            }
            if ((flags & 1u) != 0u)
            {
                float f  = sqrt(coatF0);
                float k  = (1.0f + f) / (1.0f - f);
                float a  = 1.0f - k;
                float b  = 1.0f + k;
                float3 sc = sqrt(alb);
                float3 t  = saturate(mad(b, sc, a) / mad(a, sc, b));
                alb = lerp(alb, t * t, coatWEff);
            }
            if (wetEff > 0.0f)
            {
                float3 sc = sqrt(alb);
                float3 t  = saturate(mad(2.32999992f, sc, -0.330000043f) / mad(-0.330000043f, sc, 2.32999992f));
                float w   = ((flags & 1u) == 0u) ? wetEff : (wetEff * (1.0f - coatWEff));
                alb = lerp(alb, t * t, w);
            }
            bool underwater = (rtState & 0x10000u) != 0u;
            [branch]
            if (underwater &&
                water_depth(pix, depth, ray.z, cam48.y, cam48.z, envBias, frameParams.z != 0u) > 0.0f)
            {
                float3 sc = sqrt(alb);
                float3 t  = saturate(mad(2.32999992f, sc, -0.330000043f) / mad(-0.330000043f, sc, 2.32999992f));
                alb = ((flags & 1u) == 0u) ? (t * t) : lerp(alb, t * t, 1.0f - coatWEff);
            }

            float maxA = max(alb.x, max(alb.y, alb.z));
            if (saturate(2.70270276f * (maxA - 0.0799999982f)) == 1.0f)
            {
                giFlags |= 128u;
            }
        }
    }
    RWTexture2D<float4> outGiFlags = uavTab1_192;
    outGiFlags[pix] = asfloat(giFlags);
}
