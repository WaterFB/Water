// Max Ray Tracing (Beer RR): the light of solid things' reflections, gathered over pictures (src/render/raw.rs, `LARP_RR_RAW_HISTORY`). Water's.
// It takes the place of the history that the engine keeps without Max Ray Tracing. It runs twice behind raw_energy.hlsl: once to gather, where the
// light of now is only read, and once (LAY) to lay what was gathered into the engine's targets.
//
//   dxc -T cs_6_0 -E main -Fo raw_history.dxil raw_history.hlsl
#define HALF_RAYS 1u
#define TWO 2u
#define COUNTED 4u
#define PAST 8u
#define DISTANCES 16u
#define LAY 32u
#define SHOW 64u

cbuffer Set : register(b0) {
    uint width;
    uint height;
    uint flags;
    /// So many pictures count at the most.
    uint most;
    float3 right;
    float scale_x;
    float3 up;
    float scale_y;
    float3 back;
    float depth_bias;
    // From this camera's space to that of the picture before.
    float4 old_right;
    float4 old_up;
    float4 old_back;
    float2 old_lens;
    float depth_scale;
    /// How much of the grain that is left is evened out when it is laid (0 to 1).
    float smooth;
};
Texture2D<float4> material : register(t0);
Texture2D<float> depth_in : register(t1);
Texture2D<uint> rays : register(t2);
Texture2D<float2> far_in : register(t3);
// A texel: red and green; blue, how many pictures (in quarters) and how uneven the light is around here (its spread over its mean); the surface as `material` has it; how far it is, and the scale of its light (log2).
Texture2D<uint4> past : register(t4);
Texture2D<uint4> gathered : register(t5);
ByteAddressBuffer scales_buf : register(t6);
ByteAddressBuffer engine_groups : register(t7);
RWTexture2D<uint> lit : register(u0);
RWTexture2D<uint> second_lit : register(u1);
RWTexture2D<uint4> gather : register(u2);

static const float3 LUMA = float3(0.2125, 0.7154, 0.0721);
#define SIDE 14
groupshared float4 tile_light[SIDE * SIDE]; // and how bright; less than nought: no ray
groupshared uint tile_face[SIDE * SIDE];

uint pack_title_rgb9e5(float3 color) {
    color = float3(color.r > 0.0 ? min(color.r, 65408.0) : 0.0,
                   color.g > 0.0 ? min(color.g, 65408.0) : 0.0,
                   color.b > 0.0 ? min(color.b, 65408.0) : 0.0);
    float peak = max(asfloat(0x37800000u), max(color.r, max(color.g, color.b)));
    uint bias_bits = (asuint(peak) + 0x07804000u) & 0x7f800000u;
    precise float3 mantissa = color + asfloat(bias_bits);
    uint3 m = asuint(mantissa) & 511u;
    uint exponent = (bias_bits << 4u) + 0x10000000u;
    return m.r | (m.g << 9u) | (m.b << 18u) | exponent;
}

float3 unpack_rgb9e5(uint v) {
    return float3(v & 511u, (v >> 9u) & 511u, (v >> 18u) & 511u) * exp2(float(v >> 27u) - 24.0);
}

float3 decode_normal(uint p) {
    float2 o = float2(p & 0xfffu, (p >> 12) & 0xfffu) * (2.0 / 4095.0) - 1.0;
    float z = 1.0 - abs(o.x) - abs(o.y);
    float t = saturate(-z);
    o.x += (o.x >= 0.0) ? -t : t;
    o.y += (o.y >= 0.0) ? -t : t;
    return normalize(float3(o.x, o.y, z));
}

uint face_at(uint2 p) {
    uint4 b = uint4(saturate(material[p]) * 255.0 + 0.5);
    return b.r | (b.g << 8) | (b.b << 16) | (b.a << 24);
}

float count_of(uint word) {
    return float((word >> 16) & 255u) / 4.0;
}

float uneven_of(uint word) {
    return float(word >> 24) / 16.0;
}

float rough_of(uint face) {
    return float(face >> 24) / 255.0;
}

bool alike(uint face, float3 n, float rough, float2 limits) {
    return abs(rough_of(face) - rough) <= limits.x && dot(decode_normal(face), n) >= limits.y;
}

// What is told apart: how far the roughness may differ, and how much two normals have to agree.
static const float2 EVEN = float2(0.1, 0.9);

bool alike(uint face, float3 n, float rough) {
    return alike(face, n, rough, EVEN);
}

// Brushed, ribbed or embossed metal faces another way in every pixel. Where light is evened out within a picture, a surface may differ from itself by as
// much as it does from one pixel to the next. (Never where the picture before is looked at: that left trails.)
float2 loosened(float2 limits, uint face, float3 n, float rough) {
    return float2(max(limits.x, min(abs(rough_of(face) - rough) + 0.05, 0.3)), min(limits.y, max(dot(decode_normal(face), n) - 0.1, 0.5)));
}

bool traced(uint2 p) {
    uint word = rays[(flags & HALF_RAYS) != 0u ? p >> 1 : p];
    return word != 0xffffffffu && (word & 0x20000000u) == 0u;
}

// A ray was wanted here and is not there: there were more than the engine traces in a picture. raw_energy.hlsl leaves such a pixel black.
bool missing(uint2 p) {
    uint word = rays[(flags & HALF_RAYS) != 0u ? p >> 1 : p];
    return word != 0xffffffffu && (word & 0xa0000000u) == 0xa0000000u;
}

float distance_of(float depth) {
    float z = depth_scale / (depth + depth_bias);
    return depth > 0.0 && isfinite(z) && z > 0.0 ? z : 0.0;
}

float2 ndc_of(float2 p) {
    return (p + 0.5) / float2(width, height) * float2(2.0, -2.0) + float2(-1.0, 1.0);
}

float3 to_old(float4 v) {
    return float3(dot(old_right, v), dot(old_up, v), dot(old_back, v));
}

float3 light_of(uint4 h) {
    return float3(f16tof32(h.x), f16tof32(h.x >> 16), f16tof32(h.y));
}

// What was gathered at `q`, and 1 if it is the same thing; else nought.
float4 like(int2 q, float z, float3 n, float rough, float2 limits) {
    if (any(q < 0) || any(q >= int2(width, height))) return 0.0;
    uint4 o = gathered[q];
    if (count_of(o.y) <= 0.0 || abs(f16tof32(o.w) - z) > 0.02 + 0.1 * z || !alike(o.z, n, rough, limits)) return 0.0;
    return float4(light_of(o), 1.0);
}

// What is left of the grain stands nearly still, and Ray Reconstruction takes it for something that is there. So it is evened out with the pixels
// alike around, as far as they differ by no more than so many pictures leave: what differs by more is what is mirrored. The history keeps it as it was.
float3 evened(uint2 p, uint4 h, float count) {
    float3 own = light_of(h);
    float z = f16tof32(h.w);
    float3 n = decode_normal(h.z);
    float rough = rough_of(h.z);
    float2 limits = EVEN;
    [loop] for (int c = 0; c < 9; ++c) {
        int2 q = clamp(int2(p) + int2(c % 3, c / 3) - 1, 0, int2(width, height) - 1);
        uint4 o = gathered[q];
        if (count_of(o.y) > 0.0 && abs(f16tof32(o.w) - z) <= 0.02 + 0.1 * z) limits = loosened(limits, o.z, n, rough);
    }
    // Where few pictures count, as in motion, more of what is around has to do: it reaches further, and what is right beside is not trusted to say how
    // bright it is here (with one ray for a pixel it is black or white). It is softer there, and no longer darker.
    float few = saturate((5.0 - count) / 4.0);
    int reach = int(3.5 + 3.0 * saturate((9.0 - count) / 8.0));
    float narrow = rcp(0.72 * float(reach * reach));
    float2 beside = 0.0;
    float2 wide = 0.0;
    int x, y;
    [loop] for (y = -reach; y <= reach; ++y) {
        [loop] for (x = -reach; x <= reach; ++x) {
            float4 o = like(int2(p) + int2(x, y), z, n, rough, limits);
            if (o.a <= 0.0) continue;
            float2 one = float2(1.0, dot(o.rgb, LUMA));
            wide += exp(-float(x * x + y * y) * narrow) * one;
            if (abs(x) <= 1 && abs(y) <= 1) beside += float((2 - abs(x)) * (2 - abs(y))) * one;
        }
    }
    if (!(beside.x > 0.0) || !(wide.x > 0.0)) return own;
    float middle = lerp(beside.y / beside.x, wide.y / wide.x, few);
    float grain = 2.0 * smooth * uneven_of(h.y) * middle / sqrt(count) * (1.0 + 5.0 * few);
    if (!(grain > 0.0)) return own;
    float4 sum = 0.0;
    [loop] for (y = -reach; y <= reach; ++y) {
        [loop] for (x = -reach; x <= reach; ++x) {
            float4 o = like(int2(p) + int2(x, y), z, n, rough, limits);
            if (o.a <= 0.0) continue;
            float off = (dot(o.rgb, LUMA) - middle) / grain;
            sum += exp(-float(x * x + y * y) * narrow - 0.5 * min(off * off, 100.0)) * o;
        }
    }
    return sum.a > 1e-6 ? lerp(own, sum.rgb / sum.a, saturate(2.0 * smooth)) : own;
}

void lay(uint2 p) {
    uint4 h = gathered[p];
    float count = count_of(h.y);
    if ((flags & SHOW) != 0u && count <= 0.0) {
        // Violet: nothing is gathered here; what there is comes from elsewhere.
        float3 violet = dot(unpack_rgb9e5(lit[p]), LUMA) * float3(2.0, 0.0, 2.0);
        uint word = pack_title_rgb9e5(violet);
        lit[p] = word;
        if ((flags & TWO) != 0u) second_lit[p] = word;
        return;
    }
    if (count <= 0.0 || !(traced(p) || missing(p))) return;
    float3 light = light_of(h);
    [branch] if (smooth > 0.0) light = evened(p, h, count);
    if ((flags & SHOW) != 0u) {
        // Green: as many pictures as may count; yellow: a few. Red: nothing of the picture before fits here. Blue: there is no picture before.
        float full = saturate((count - 1.0) / max(float(most) - 1.0, 1.0));
        float3 colour = count > 1.25 ? float3(1.0 - full, 0.5 + 0.5 * full, 0.0) : float3(1.0, 0.0, 0.0);
        light = (dot(light, LUMA) * 2.0) * ((flags & PAST) != 0u ? colour : float3(0.0, 0.0, 1.0));
        // The right half: one even light for every 64 by 64 pixels. Grain that is still seen there does not come from this light.
        if (p.x >= width / 2u) {
            float2 even = 0.0;
            [loop] for (uint i = 0u; i < 64u; ++i) {
                uint2 q = (p & ~63u) + uint2(i % 8u, i / 8u) * 8u + 4u;
                if (any(q >= uint2(width, height))) continue;
                uint4 o = gathered[q];
                if (count_of(o.y) > 0.0) even += float2(dot(light_of(o), LUMA), 1.0);
            }
            light = even.y > 0.0 ? even.x / even.y : 0.0;
        }
    }
    uint word = pack_title_rgb9e5(light);
    lit[p] = word;
    if ((flags & TWO) != 0u) second_lit[p] = word;
}

[numthreads(8, 8, 1)]
void main(uint3 gid : SV_GroupID, uint3 gtid : SV_GroupThreadID, uint3 id : SV_DispatchThreadID, uint index : SV_GroupIndex) {
    uint2 p = id.xy;
    bool inside = all(p < uint2(width, height));
    bool nothing = (flags & COUNTED) != 0u && any(engine_groups.Load3(0u) == 0u);
    if ((flags & LAY) != 0u) {
        if (inside && !nothing) lay(p);
        return;
    }
    int2 base = int2(gid.xy) * 8 - 3;
    for (uint i = index; i < SIDE * SIDE; i += 64u) {
        int2 q = base + int2(i % SIDE, i / SIDE);
        float4 light = float4(0.0, 0.0, 0.0, -1.0);
        uint face = 0u;
        if (all(q >= 0) && all(q < int2(width, height))) {
            face = face_at(q);
            if (traced(q)) {
                light.rgb = unpack_rgb9e5(lit[q]);
                light.a = dot(light.rgb, LUMA);
            }
        }
        tile_light[i] = light;
        tile_face[i] = face;
    }
    GroupMemoryBarrierWithGroupSync();
    if (!inside) return;

    float z = distance_of(depth_in[p]);
    float out_scale = asfloat(scales_buf.Load(4u));
    if (nothing || z == 0.0 || !(isfinite(out_scale) && out_scale > 0.0)) {
        gather[p] = 0u;
        return;
    }
    // (As it is kept, so that a scale that stays the same is the same to the bit.)
    uint scale_bits = f32tof16(log2(out_scale));
    int middle = int(gtid.y + 3u) * SIDE + int(gtid.x) + 3;
    uint face = tile_face[middle];
    float3 n = decode_normal(face);
    float rough = rough_of(face);

    // How bright it is around here now, and how uneven.
    float3 sums = 0.0;
    float3 around = 0.0;
    int x, y;
    [loop] for (y = -3; y <= 3; ++y) {
        [loop] for (x = -3; x <= 3; ++x) {
            int at = middle + y * SIDE + x;
            float bright = tile_light[at].a;
            if (bright >= 0.0 && alike(tile_face[at], n, rough)) {
                sums += float3(1.0, bright, bright * bright);
                around += tile_light[at].rgb;
            }
        }
    }

    float mean = sums.x > 0.0 ? sums.y / sums.x : 0.0;
    float spread = sums.x > 0.0 ? sqrt(max(sums.z / sums.x - mean * mean, 0.0)) : 0.0;
    float uneven_now = mean > 0.0 ? min(spread / mean, 15.0) : 0.0;

    float3 light = 0.0;
    float count = 0.0;
    float uneven = 0.0;
    float speed = 0.0;
    [branch] if ((flags & PAST) != 0u) {
        float3 ray = float3(ndc_of(p) / float2(scale_x, scale_y), -1.0);
        // What a flat mirror shows moves as if it lay behind the mirror, as far as the ray went; on what is bent or rough it goes with the surface.
        float near = rcp(z);
        float k = near;
        [branch] if ((flags & DISTANCES) != 0u) {
            float flat = 1.0;
            const int2 cross[4] = { int2(-2, 0), int2(2, 0), int2(0, -2), int2(0, 2) };
            [loop] for (uint c = 0u; c < 4u; ++c) {
                uint other = tile_face[middle + cross[c].y * SIDE + cross[c].x];
                if (alike(other, n, rough)) flat = min(flat, dot(decode_normal(other), n));
            }
            float mirror = smoothstep(0.98, 0.998, flat) * (1.0 - saturate((rough - 0.45) / 0.2));
            float along = length(ray);
            float sum = 0.0;
            float found = 0.0;
            [loop] for (y = -1; y <= 1; ++y) {
                [loop] for (x = -1; x <= 1; ++x) {
                    int2 q = int2(p) + int2(x, y);
                    if (any(q < 0) || any(q >= int2(width, height)) || !alike(tile_face[middle + y * SIDE + x], n, rough)) continue;
                    float far = far_in[q].x;
                    if (!isfinite(far) || far == 0.0) continue;
                    sum += far < 0.0 || far >= 65504.0 ? 0.0 : rcp(z + far / along);
                    found += 1.0;
                }
            }
            if (found > 0.0) k = lerp(near, sum / found, mirror);
        }
        float3 there = to_old(float4(ray, k));
        [branch] if (there.z < -0.0001) {
            float2 at = (there.xy * old_lens / -there.z * float2(0.5, -0.5) + 0.5) * float2(width, height) - 0.5;
            // (What stands still is not smeared by the last digits.)
            at = all(abs(at - round(at)) < 0.02) ? round(at) : at;
            speed = length(at - float2(p));
            float3 surface = to_old(float4(ray * z, 1.0));
            float3 facing = float3(dot(n, right), dot(n, up), dot(n, back));
            facing = to_old(float4(facing, 0.0));
            float scale = f16tof32(scale_bits);
            float2 part = frac(at);
            int2 corner = int2(floor(clamp(at, -2.0, 65536.0)));
            float weight = 0.0;
            [loop] for (uint t = 0u; t < 4u; ++t) {
                int2 one = int2(t & 1u, t >> 1);
                int2 q = corner + one;
                float w = (one.x != 0 ? part.x : 1.0 - part.x) * (one.y != 0 ? part.y : 1.0 - part.y);
                if (w <= 0.0 || any(q < 0) || any(q >= int2(width, height))) continue;
                uint4 h = past[q];
                float hz = f16tof32(h.w);
                float n_h = count_of(h.y);
                if (!(hz > 0.0) || !(n_h > 0.0) || !alike(h.z, n, rough)) continue;
                // It has to lie in the plane of this one.
                float3 was = float3(ndc_of(q) / old_lens, -1.0) * hz;
                if (abs(dot(was - surface, facing)) > 0.02 + 0.03 * z) continue;
                light += w * exp2(scale - f16tof32(h.w >> 16)) * float3(f16tof32(h.x), f16tof32(h.x >> 16), f16tof32(h.y));
                count += w * n_h;
                uneven += w * uneven_of(h.y);
                weight += w;
            }
            if (weight > 0.1 && all(isfinite(light))) {
                light /= weight;
                count /= weight;
                uneven /= weight;
            } else {
                light = 0.0;
                count = 0.0;
                uneven = 0.0;
            }
        }
        // What no longer fits what is seen around here goes, but not at once. Where few rays meet a bright light, none doing so for a picture is
        // no change: there it goes with its age alone.
        float bright = dot(light, LUMA);
        if (sums.x > 0.0 && bright > 0.0) {
            float gone = 0.25 / (1.0 + uneven * uneven);
            light *= lerp(bright, clamp(bright, mean - spread, mean + spread), gone) / bright;
        }
    }
    uneven = count > 0.0 ? (mean > 0.0 ? lerp(uneven, uneven_now, 0.125) : uneven) : uneven_now;
    // The faster it moves, the less the past is worth.
    count = min(count, max(float(most) / (1.0 + 0.25 * speed), 1.0));
    float4 own = tile_light[middle];
    // A spark: one ray that met far more light than any around it. Gathered, it would stay for as many pictures. It is as bright as the brightest beside it.
    [branch] if (smooth > 0.0 && own.a > 0.0) {
        float2 limits = EVEN;
        [loop] for (y = -1; y <= 1; ++y) {
            [loop] for (x = -1; x <= 1; ++x) {
                uint other = tile_face[middle + y * SIDE + x];
                if (other != 0u) limits = loosened(limits, other, n, rough);
            }
        }
        float brightest = 0.0;
        float others = 0.0;
        [loop] for (int i = 0; i < 49; ++i) {
            int at = middle + (i / 7 - 3) * SIDE + i % 7 - 3;
            if (at == middle || tile_light[at].a < 0.0 || !alike(tile_face[at], n, rough, limits)) continue;
            brightest = max(brightest, tile_light[at].a);
            others += 1.0;
        }
        if (others >= 12.0 && own.a > brightest) own.rgb *= lerp(1.0, brightest / own.a, saturate(2.0 * smooth));
    }
    if (own.a >= 0.0) {
        count = min(count, float(most) - 1.0) + 1.0;
        light = lerp(light, own.rgb, rcp(count));
    } else if (count <= 0.0 && sums.x > 0.0 && missing(p)) {
        // No ray, and nothing from before: what those around it found is better than black.
        light = around / sums.x;
        count = 1.0;
    }
    uint3 half_light = f32tof16(min(light, 65000.0));
    gather[p] = uint4(half_light.r | (half_light.g << 16), half_light.b | (min(uint(count * 4.0 + 0.5), 255u) << 16) | (min(uint(uneven * 16.0 + 0.5), 255u) << 24), face, f32tof16(z) | (scale_bits << 16));
}
