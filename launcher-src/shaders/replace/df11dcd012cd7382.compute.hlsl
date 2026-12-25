// df11dcd012cd7382, CS_TAA2_Resolve. One 8x8 tile per two Wave32s.
// Keep the 3x3 reductions in console order (x outer, y inner), but store
// rows across lanes. Stream depth and colour separately and defer the
// lightness reads until both wave votes pass. Only the halo needs a barrier.

cbuffer UserData : register(b0, space0) { uint4 ud[2]; };
cbuffer Resolve : register(b128, space1) { float4 params[12]; };
cbuffer Camera : register(b129, space1) { float4 transform[30]; };

ByteAddressBuffer exposure : register(t128, space1);
ByteAddressBuffer cameraRay : register(t129, space1);
ByteAddressBuffer historyExposure : register(t130, space1);

Texture2D<float4> depthTex       : register(t0, space2);
Texture2D<float4> colourTex      : register(t1, space2);
Texture2D<float4> currentMask2   : register(t2, space2);
Texture2D<float4> currentMask4   : register(t3, space2);
Texture2D<float4> historyTex     : register(t4, space2);
Texture2D<uint4>  maskFlags      : register(t5, space2);
Texture2D<float4> motionTex      : register(t6, space2);
Texture2D<uint4>  materialFlags  : register(t7, space2);
Texture2D<uint4>  packedMask4    : register(t8, space2);
Texture2D<float4> flickerHistory : register(t9, space2);
Texture2D<float4> reactiveTex    : register(t10, space2);
Texture2D<uint4>  packedMask2    : register(t11, space2);
Texture2D<float4> toneTex        : register(t12, space2);
Texture2D<float4> edgeTex        : register(t13, space2);
Texture2D<float4> confidenceTex  : register(t14, space2);

RWTexture2D<float4> mask4Out   : register(u0, space2);
RWTexture2D<float4> mask2Out   : register(u1, space2);
RWTexture2D<float4> historyOut : register(u2, space2);
RWTexture2D<float4> flickerOut : register(u3, space2);
RWTexture2D<float4> packedOut  : register(u4, space2);
RWTexture2D<float4> colourOut  : register(u5, space2);

SamplerState s0 : register(s0, space0);
SamplerState s1 : register(s1, space0);

groupshared float tileDepth[100];
groupshared float tileY[100];
groupshared float tileCo[100];
groupshared float tileCg[100];
groupshared float tileAlpha[100];
groupshared float tileLight[100];
// One flicker vote per host wave: bit 0 slow, bit 1 non-sky.
groupshared uint waveVotes[2];

static const float LIMIT = asfloat(0x7f7fffffu);
static const float NINTH = asfloat(0x3de38e39u);
static const float2 REFERENCE_SIZE = float2(2560, 1440);

// Cache the reused rows once per lane. The four sidecars mirror the
// promoted Wave 6 bindings. Only the three raw roots need packed offsets.
static float4 sourceSize;
static float4 blendParams;
static float4 filterParams;
static float4 outputSize;
static float4 motionParams;
static uint biases;

uint srv_bias(uint i)
{
    return ((biases >> (2u * i)) & 3u) << 2u;
}

// v_mul_legacy with a reciprocal. The translation guards the numerator
// explicitly (including 0 * infinity), then multiplies by the reciprocal.
float legacy(float x, float inv)
{
    precise float product = x * inv;
    return x == 0.0f ? 0.0f : product;
}

float2 scale_uv(float2 p, float2 inv)
{
    return float2(legacy(p.x, inv.x), legacy(p.y, inv.y));
}

float3 scale_colour(float3 c, float inv)
{
    return float3(legacy(c.x, inv), legacy(c.y, inv), legacy(c.z, inv));
}

// v_med3_f32, including the original ordering for NaNs and crossed bounds.
float4 median3(float4 a, float4 b, float4 c)
{
    return max(min(a, b), min(max(a, b), c));
}

float magnitude(float2 v)
{
    return sqrt(mad(v.x, v.x, v.y * v.y));
}

float velocity(float2 v)
{
    return max(1.0e-6f, magnitude((REFERENCE_SIZE * v) * sourceSize.zw));
}

float lab_curve(float raw, float normalized, float slope)
{
    precise float exponent = asfloat(0x3eaaaaabu) * log2(abs(normalized));
    return select(normalized > asfloat(0x3c1118c2u), exp2(exponent), mad(slope, raw, asfloat(0x3e0d3dcbu)));
}

// The console uses its own atan polynomial, axis cases and sine reduction.
float compute_lch_luma(float3 rgb, float tone_scale)
{
    float3 c = rgb * tone_scale;
    float X = mad(asfloat(0x3e38c49cu), c.b, mad(asfloat(0x3eb71437u), c.g, asfloat(0x3ed32d7cu) * c.r));
    float Y = mad(asfloat(0x3d93d07du), c.b, mad(asfloat(0x3f371437u), c.g, asfloat(0x3e59c6edu) * c.r));
    float Z = mad(asfloat(0x3f734721u), c.b, mad(asfloat(0x3df41aefu), c.g, asfloat(0x3c9e6221u) * c.r));

    float Xn = asfloat(0x3f86ae1du) * X;
    float Zn = asfloat(0x3f6b1f0au) * Z;

    float fX = lab_curve(X, Xn, asfloat(0x41031822u));
    float fY = lab_curve(Y, Y, asfloat(0x40f92f1bu));
    float fZ = lab_curve(Z, Zn, asfloat(0x40e4dc74u));

    float a = 500.0f * (fX - fY);
    float b = 200.0f * (fY - fZ);

    float q = legacy(b, 1.0f / a);
    float aq = abs(q);
    bool gt1 = !(aq <= 1.0f);
    float z = select(gt1, 1.0f / aq, aq);
    float z2 = z * z;
    float poly = mad(z2, asfloat(0x3caaae5fu), asfloat(0xbdae5a36u));
    poly = mad(poly, z2, asfloat(0x3e3876e2u));
    poly = mad(poly, z2, asfloat(0xbea91d04u));
    poly = mad(poly, z2, asfloat(0x3f7ff738u));
    float at = select(gt1, mad(-z, poly, asfloat(0x3fc90fdbu)), z * poly);
    if (!(0.0f <= q)) at = -at;

    float ang = at;
    if (a < 0.0f && b >= 0.0f) ang = asfloat(0x40490fdbu) + at;
    if (a < 0.0f && b < 0.0f)  ang = asfloat(0xc0490fdbu) + at;
    if (a == 0.0f && b < 0.0f) ang = asfloat(0xbfc90fdbu);
    if (a == 0.0f && b >= 0.0f) ang = asfloat(0x3fc90fdbu);

    float deg = select(ang >= 0.0f, asfloat(0x42652ee0u) * ang, mad(ang, asfloat(0x42652ee0u), 360.0f));
    float h = (deg - 90.0f) * asfloat(0x3ab60b60u);
    float hf = mad(asfloat(0x3ab60b60u), deg - 90.0f, -trunc(h));
    float sn = sin((hf - round(hf)) * asfloat(0x40c90fdbu));

    float C = sqrt(mad(b, b, a * a));
    float L = mad(fY, 116.0f, -16.0f);
    float hk = max(0.0f, mad(fY, asfloat(0xc039999au), asfloat(0x4039999au))) * C;
    precise float result = 0.01f * mad(hk, mad(abs(sn), asfloat(0x3ded9168u), asfloat(0x3dae147bu)), L);
    return result;
}

float chroma_g(float3 c)
{
    return mad(-0.25f, c.b, mad(c.g, 0.5f, -0.25f * c.r));
}

void preload(uint tid, int2 origin, float gain, float tone, bool useLight)
{
    // Exactly one iteration for threads 36..63, two for 0..35. The
    // console's clear at LDS byte 2400 has no reader and is omitted.
    [loop]
    for (uint i = tid; i < 100; i += 64)
    {
        int3 p = int3(origin - 1 + int2(i % 10, i / 10), 0);
        precise float4 c = max(0.0f, gain * colourTex.Load(p));
        float y = mad(0.25f, c.b + c.r, 0.5f * c.g);
        float3 yc = float3(y, 0.5f * (c.r - c.b), chroma_g(c.rgb));
        tileDepth[i] = depthTex.Load(p).x;
        float3 mapped = scale_colour(yc, 1.0f / mad(y, tone, 1.0f));
        tileY[i] = mapped.x;
        tileCo[i] = mapped.y;
        tileCg[i] = mapped.z;
        tileAlpha[i] = c.a;
        [branch]
        if (useLight)
            tileLight[i] = compute_lch_luma(c.rgb, tone);
    }
}

uint neighbour(uint i)
{
    return i / 3 + (i % 3) * 10;
}

int2 dilate(uint start, int2 src, out float best, out float centre)
{
    // Strict greater keeps the first sample on ties. If no depth beats
    // -FLT_MAX the console leaves both motion coordinates at zero.
    best = -LIMIT;
    uint winner = 9;
    centre = 0;
    [loop]
    for (uint x = 0; x < 3; ++x)
    {
        [unroll]
        for (uint y = 0; y < 3; ++y)
        {
            float d = tileDepth[start + x + 10 * y];
            if (y == 1) centre = select(x == 1, d, centre);
            winner = select(d > best, 3 * x + y, winner);
            best = max(d, best);
        }
    }
    int2 p = src + int2(winner / 3, winner % 3) - 1;
    int2 end = int2(sourceSize.xy - 1.0f);
    return select(winner == 9, int2(0, 0), clamp(p, min(0, end), max(0, end)));
}

float2 motion(int2 p)
{
    float2 v = motionTex.Load(int3(p, 0)).xy;
    precise float2 result = (any(abs(v) > 0.01f) ? 1.0f : 0.0f) * v;
    return result;
}

float4 read_colour(uint i)
{
    return float4(tileY[i], tileCo[i], tileCg[i], tileAlpha[i]);
}

float4 neighbourhood(uint start, out float3 mean, out float3 sigma)
{
    float4 first = read_colour(start);
    float3 low = min(LIMIT, first.xyz);
    float3 high = max(-LIMIT, first.xyz);
    precise float3 sum = first.xyz;
    precise float3 square = sum * sum;
    precise float total = filterParams.w;
    precise float4 filtered = total * first;
    // The remaining eight weights occupy exactly two constant rows.
    [loop]
    for (uint row = 0; row < 2; ++row)
    {
        float4 weights = params[7 + row];
        [unroll]
        for (uint j = 0; j < 4; ++j)
        {
            uint offset = row == 0 ? neighbour(1 + j) : neighbour(5 + j);
            float4 c = read_colour(start + offset);
            low = min(low, c.xyz);
            high = max(high, c.xyz);
            sum += c.xyz;
            square = mad(c.xyz, c.xyz, square);
            total = weights[j] + total;
            filtered = mad(weights[j], c, filtered);
        }
    }
    mean = NINTH * sum;
    sigma = sqrt(abs(mad(NINTH, square, -(mean * mean))));
    filtered *= 1.0f / max(1.0f, total);
    return float4(median3(filtered, float4(low, 0), float4(high, 0)).xyz, filtered.a);
}

// Five bilinear taps. The denominator is accumulated independently of
// the four channels, with the top and bottom weights combined first.
float4 history(float2 uv)
{
    float2 size = outputSize.xy;
    float2 base = floor(mad(size, uv, -0.5f));
    float2 centre = base + 0.5f;
    float2 f = mad(size, uv, -centre);
    float2 ff = f * f;
    float2 halfF = 0.5f * f;
    float2 t = mad(f, f, -f);
    float2 w0 = mad(f, f, -0.5f * mad(f, ff, f));
    float2 w12 = mad(-halfF, t, 1.0f) - w0;
    float2 w3 = halfF * t;
    float left = w12.y * w0.x;
    float norm = mad(w12.x, mad(halfF.y, t.y, w0.y), left);
    norm = mad(w12.y, w12.x, norm);
    norm = mad(w12.y, w3.x, norm);
    float2 w1 = 1.0f + mad(1.5f, ff * f, -2.5f * ff);
    float2 inv = 1.0f / size;
    float2 mid = scale_uv(mad(w12 - w1, 1.0f / w12, centre), inv);
    float2 lo = scale_uv(base - 0.5f, inv);
    float2 hi = scale_uv(base + 2.5f, inv);
    float4 c = historyTex.SampleLevel(s0, float2(mid.x, lo.y), 0) * (w12.x * w0.y);
    c = mad(historyTex.SampleLevel(s0, float2(lo.x, mid.y), 0), left, c);
    c = mad(historyTex.SampleLevel(s0, mid, 0), w12.y * w12.x, c);
    c = mad(historyTex.SampleLevel(s0, float2(hi.x, mid.y), 0), w12.y * w3.x, c);
    c = mad(historyTex.SampleLevel(s0, float2(mid.x, hi.y), 0), w12.x * w3.y, c);
    precise float invNorm = 1.0f / norm;
    return max(0.0f, float4(scale_colour(c.rgb, invNorm), legacy(c.a, invNorm)));
}

float2 project(float3 v, uint row)
{
    precise float3 clip = transform[row].xyw * v.x;
    clip = mad(transform[row + 1].xyw, v.y, clip);
    clip = mad(transform[row + 2].xyw, v.z, clip);
    clip = transform[row + 3].xyw + clip;
    return scale_uv(clip.xy, 1.0f / clip.z);
}

float reprojection(float2 pixel, float2 uv, float2 prev, float depth,
                   out float linearDepth, out float2 delta)
{
    uint offset = srv_bias(1);
    float4 a = asfloat(cameraRay.Load4(offset + 8));
    float4 b = asfloat(cameraRay.Load4(offset + 24));
    float3 c = asfloat(cameraRay.Load3(offset + 40));
    linearDepth = legacy(a.x, 1.0f / ((a.y + 1.0f) - depth));
    float2 ndc = mad(uv, float2(2, -2), float2(-1, 1));
    float3 ray = mad(float3(a.z, b.y, c.x), ndc.x,
                     mad(float3(a.w, b.z, c.y), ndc.y, float3(b.x, b.w, c.z)));
    float2 old = project(ray * linearDepth, 26);
    float2 here = project(mad(ray, linearDepth, params[3].xyz), 22);
    delta = sourceSize.xy * mad(float2(-0.5f, 0.5f), here, mad(outputSize.zw, pixel, -0.5f));
    return velocity(sourceSize.xy * (prev - mad(old, float2(0.5f, -0.5f), 0.5f)));
}

float clip_width(float2 uv, int2 src, float3 reactive, float speed, float reproj,
                 float2 delta, float linearDepth, out float edge)
{
    uint flags = materialFlags.Load(int3(src, 0)).y;
    float divisor = (flags & 23u) == 16u ? 0.1f : 5.0f;
    float amount = max(saturate(reproj * (1.0f / divisor)), saturate(0.05f * velocity(delta)));
    bool active = reactive.z > 0.0f;
    float start = active ? 1.0f : ((asuint(params[5].w) & 4u) ? 2.5f : 2.0f);
    float width = mad(amount, (active ? 0.5f : 1.0f) - start, start);

    float4 g = edgeTex.GatherRed(s0, uv);
    edge = saturate(10.0f * max(max(max(g.x, g.y), g.z), g.w));
    width = mad(edge, 0.5f - width, width);
    width = mad(min(params[11].x, width) - width, reactive.y, width);
    width = mad(0.25f - width, saturate(magnitude(delta) * float(active)), width);
    float fade = saturate(mad(asfloat(0xbd888889u), linearDepth, 1.0f));
    precise float result = mad(saturate(0.01f * speed) * (0.25f - width), fade, width);
    return result;
}

float flicker_edge(uint start, bool active, out float edge)
{
    float samples[9];
    float first = tileLight[start];
    samples[0] = first;
    float low = min(LIMIT, first), high = max(-LIMIT, first);
    precise float sum = first, square = first * first;
    [unroll]
    for (uint i = 1; i < 9; ++i)
    {
        float l = tileLight[start + neighbour(i)];
        samples[i] = l;
        low = min(low, l);
        high = max(high, l);
        sum += l;
        square = mad(l, l, square);
    }

    float inv = 1.0f / (high - low);
    uint mask = 16;
    [unroll]
    for (uint i = 0; i < 8; ++i)
    {
        uint k = i + uint(i >= 4);
        float r = legacy(abs(samples[k] - samples[4]), inv);
        mask |= select(r > 0.75f, 0u, 1u << k);
    }
    edge = float(!active && mask != 16 && (mask & 54) != 54 && (mask & 27) != 27 &&
                 (mask & 216) != 216 && (mask & 432) != 432 && (mask & 495) != 495);
    float mean = NINTH * sum;
    precise float sigma = sqrt(abs(mad(NINTH, square, -(mean * mean))));
    return saturate(saturate(3.0f * sigma) * edge);
}

float2 flicker(uint start, float2 centreUV, float centreDepth, float centreSpeed,
               float3 reactive, float edge, float confidence, float alpha)
{
    float previous = flickerHistory.SampleLevel(s0, centreUV, 0).x;
    float pattern;
    float current = flicker_edge(start, reactive.z > 0.0f, pattern);
    float acc = mad(clamp(confidence, 0.0f, 0.95f), previous - current, current);
    bool movingSky = centreDepth == 0.0f && any(abs(params[3]) > 0.0f);
    float reject = max(max(centreSpeed, float(movingSky)), float(reactive.x > 0.0f));
    reject = max(max(max(0.1f * pattern, saturate(10.0f * reactive.y)), float(edge > 0.0f)), reject);
    precise float next = (1.0f - reject) * (asfloat(0x3eaaaaabu) + alpha);
    return float2(saturate(next) * acc, next);
}

float history_confidence(float4 h, float tone, float toneSample, float3 filtered,
                         float3 reactive, float trust, out float3 yc, out float inv)
{
    // Apply the history exposure after summing R+B and differencing R-B.
    float gain = asfloat(historyExposure.Load(srv_bias(2)));
    float y = mad(0.25f, gain * (h.b + h.r), 0.5f * (gain * h.g));
    yc = float3(y, gain * ((h.r - h.b) * 0.5f), chroma_g(gain * h.rgb));
    inv = 1.0f / mad(y, tone, 1.0f);
    float3 diff = abs(mad(yc, inv, -filtered.xyz)) * toneSample;
    float distance = sqrt(mad(diff.z, diff.z, mad(diff.y, diff.y, diff.x * diff.x)));
    float weight = mad(-0.5f * reactive.x, saturate(4.0f * distance), 1.0f);
    float conf = weight * trust;
    return mad(mad(-weight, trust, min(blendParams.x, conf)), float(reactive.z > 0.0f), conf);
}

float3 blend_history(float3 yc, float inv, float3 mean, float3 sigma, float3 filtered,
                     float2 prev, float depth, float speed, float reproj, float width,
                     float conf, float flickerValue)
{
    if (all(prev >= 0.0f) && all(prev <= 1.0f))
    {
        float3 extent = mad(blendParams.z * sigma, width, 1.0e-8f);
        float3 delta = mad(yc, inv, -mean);
        float3 ratio = abs(delta) * abs(1.0f / extent);
        ratio = select(abs(delta) == 0.0f, 0.0f, ratio);
        float r = max(max(ratio.x, ratio.y), ratio.z);
        float3 original = scale_colour(yc, inv);
        float3 clipped = select(r > 1.0f, mad(delta, 1.0f / r, mean), original);

        float flag = float(flickerValue > 0.1f);
        float blend = max(float(asuint(filterParams.x)), flag);
        float bg = saturate(mad(-10.0f, speed, 1.0f)) * saturate(mad(asfloat(0xc3f9ffffu), depth, 1.0f));
        float limit = mad(bg, blendParams.y - blendParams.x, blendParams.x);
        float w = blendParams.w * conf;
        limit = mad(mad(0.98f, w, -limit), flag, limit);
        float amount = max(min(w, 0.0f), min(max(w, 0.0f), limit));
        float3 current = mad(w, filtered.xyz - mean, mean);
        float restore = (blend * conf) * saturate(mad(reproj, -2.0f, 1.0f));
        float3 previous = mad(restore, original - clipped, clipped);
        precise float3 result = mad(amount, previous - current, current);
        return result;
    }
    return mean;
}

float4 unpack_mask(uint bits, uint format)
{
    if (asint(format) < 0)
        return saturate(float4((bits.xxxx >> uint4(0, 4, 8, 12)) & 15u) * asfloat(0x3d888889u));
    return saturate(float(bits & 255u) * asfloat(0x3b808081u)).xxxx;
}

float4 filter_mask(Texture2D<float4> tex, float2 uv, float4 value, float factor)
{
    float2 step = sourceSize.zw;
    float4 centre = tex.SampleLevel(s1, uv, 0);
    float4 top = tex.SampleLevel(s1, float2(uv.x, uv.y - step.y), 0);
    float4 left = tex.SampleLevel(s1, float2(uv.x - step.x, uv.y), 0);
    float4 right = tex.SampleLevel(s1, float2(step.x + uv.x, uv.y), 0);
    float4 bottom = tex.SampleLevel(s1, float2(uv.x, step.y + uv.y), 0);
    float4 low = min(min(min(min(centre, top), left), right), bottom);
    float4 high = max(max(max(max(centre, top), left), right), bottom);
    precise float4 result = mad(factor, median3(value, low, high) - centre, centre);
    return result;
}

float pack_rgb9e5(float3 rgb)
{
    float3 c = clamp(rgb, 0.0f, 65408.0f);
    float peak = max(max(max(asfloat(0x37800000u), c.r), c.g), c.b);
    uint exponent = (asuint(peak) + 125845504u) & 0x7f800000u;
    uint3 m = asuint(asfloat(exponent) + c);
    // The shifts deliberately retain the carry bits from rounding.
    return asfloat(((exponent << 4) + 0x10000000u) | (m.b << 18) | (m.g << 9) | (m.r & 511u));
}

[WaveSize(32)]
[numthreads(64, 1, 1)]
void main(uint3 group : SV_GroupID, uint tid : SV_GroupIndex)
{
    // Reconstruct the console lane before the wave-wide flicker tests.
    uint index = (WaveReadLaneFirst(tid) & 32u) | WaveGetLaneIndex();
    uint2 lane = uint2(index & 7, index >> 3);
    int2 origin = int2(group.xy << 3);
    int2 pixel = origin + int2(lane);
    motionParams = params[10];
    biases = ud[1].z;
    bool useLight = asuint(motionParams.y) != 0;
    float toneSample = toneTex.Load(int3(0, 0, 0)).x;
    float tone = mad(params[11].y, toneSample, params[11].z);
    float2 gains = asfloat(exposure.Load2(srv_bias(0)));
    preload(index, origin, gains.x, tone, useLight);
    GroupMemoryBarrierWithGroupSync();

    uint start = lane.x + lane.y * 10;
    filterParams = params[6];
    float3 mean, sigma;
    float4 filtered = neighbourhood(start, mean, sigma);

    outputSize = params[2];
    sourceSize = params[0];
    float2 pos = float2(uint2(pixel)) + 0.5f;
    precise float2 uv = outputSize.zw * pos;
    precise float2 coord = sourceSize.xy * uv;
    int2 src = int2(floor(coord));
    float best, centre;
    int2 dilated = dilate(start, src, best, centre);
    float3 reactive = reactiveTex.SampleLevel(s0, uv, 0).xzw;
    float2 nearMotion = motion(dilated);
    float2 centreMotion = motion(src);
    bool useCentre = magnitude(sourceSize.zw * nearMotion) > abs(motionParams.x) || reactive.z > 0.0f;
    float2 mv = useCentre ? centreMotion : nearMotion;
    float depth = useCentre ? centre : best;
    float2 prev = mad(sourceSize.zw, mv, uv);
    float2 chosen = float2(useCentre ? src : dilated) * sourceSize.zw;
    float trust = confidenceTex.SampleLevel(s0, chosen, 0).x;
    float speed = velocity(mv);

    float linearDepth, edge;
    float2 delta;
    float reproj = reprojection(pos, uv, prev, depth, linearDepth, delta);
    float width = clip_width(uv, int2(coord), reactive, speed, reproj, delta, linearDepth, edge);

    float4 h = history(prev);
    float centreSpeed = saturate(velocity(centreMotion));

    // Both votes cover the console wave, which is the whole 64-lane group. The slow and
    // non-sky lanes can differ. Host waves are 32 lanes, so each half votes into its own
    // word and the group ORs the two: both halves then take the same flicker branch, and
    // neither half's history flickers against the other (as group_any in
    // water_transmission.hlsli does for its waves).
    uint vote = (WaveActiveAnyTrue(!(centreSpeed >= 1.0f)) ? 1u : 0u)
              | (WaveActiveAnyTrue(centre != 0.0f) ? 2u : 0u);
    if (WaveIsFirstLane()) waveVotes[index >> 5] = vote;
    GroupMemoryBarrierWithGroupSync();
    uint votes = waveVotes[0] | waveVotes[1];
    bool slow = (votes & 1u) != 0u;
    bool nonSky = (votes & 2u) != 0u;
    blendParams = params[9];
    float3 historyYC;
    float inv;
    float conf = history_confidence(h, tone, toneSample, filtered.xyz, reactive, trust, historyYC, inv);
    float2 flick = 0;
    [branch]
    if (useLight && slow && nonSky)
    {
        float2 centreUV = mad(sourceSize.zw, centreMotion, uv);
        flick = flicker(start, centreUV, centre, centreSpeed, reactive, edge, conf, h.a);
    }
    precise float3 yc = blend_history(historyYC, inv, mean, sigma, filtered.xyz, prev,
                                      depth, speed, reproj, width, conf, flick.x);
    float3 rgb = float3((yc.x + yc.y) - yc.z, yc.z + yc.x, (yc.x - yc.y) - yc.z);
    precise float3 output = gains.y * scale_colour(rgb, 1.0f / mad(-yc.x, tone, 1.0f));

    float4 mask4 = 0;
    float2 mask2 = 0;
    [branch]
    if (asuint(params[4].z) != 0)
    {
        uint flags = maskFlags.Load(int3(int2(coord), 0)).y;
        int3 p = int3(int2(sourceSize.xy * ((flags & 128u) ? uv : prev)), 0);
        mask4 = unpack_mask(packedMask4.Load(p).x, asuint(params[4].w));
        float4 aux = unpack_mask(packedMask2.Load(p).x, asuint(params[5].x));
        if (asuint(filterParams.x) == 0)
        {
            mask4 = filter_mask(currentMask4, uv, mask4, params[5].y);
            aux = filter_mask(currentMask2, uv, aux, params[5].z);
        }
        mask2 = aux.xy;
    }

    colourOut[pixel] = float4(output, filtered.a);
    if (useLight)
        flickerOut[pixel] = flick.xxxx;
    if (asuint(filterParams.z) != 0)
        packedOut[pixel] = pack_rgb9e5(output).xxxx;
    else
        historyOut[pixel] = float4(output, flick.y);
    mask4Out[pixel] = mask4;
    mask2Out[pixel] = mask2.xyxx;
}
