// DLSS Ray Reconstruction's guides from the title's G-buffer (src/render/rr/guides.rs); one thread a render pixel.
//
//   dxc -T cs_6_0 -E main -O3 -HV 2021 -Fo rr_guides.dxil rr_guides.hlsl
//
// From Fidelity (larp-gpu's rr/convert.hlsl, GPL-3.0-or-later, and those it credits). The strength of the normals' filter is a constant here.
//
// In: the G-buffer's albedo (sRGB), smoothness and octahedral normal, and
// double-square-rooted specular reflectance; the dispatch's depth and motion
// vectors; the copy of the reflections' hit distance (crate::rr::hit) and
// its marker; the last frame's history (ours). Out: linear diffuse albedo,
// specular albedo, world normal with linear roughness in alpha, the hit
// distance at each render pixel, the responsivity mask, the specular motion
// vectors, and this frame's history. The sky's values are NVIDIA's (DLSS-RR
// guide 3.4.1 to 3.4.9).
//
// The hit distance at a pixel, first that applies:
// - its texel's, if the copy is confirmed (its marker holds this dispatch's
//   ticket) and the texel holds a compatible sample of a ray of its own: a
//   hit's distance, or FAR for a ray that left the scene. With phase
//   enabled, also check the inferred trace pixel against this surface, even
//   for a miss.
// - without one, the one neighbouring texel (of eight) of a ray of its own
//   whose candidate pixel is on the same surface (depth and normal), its
//   value as it is, never a mean (a 2 m car beside an 80 m building gives
//   2 or 80, not 41);
// - the last frame's where the motion vectors lead: of the texels around
//   that point (three by three) on the same surface whose value was that
//   frame's own ray's (not itself taken from elsewhere: one frame at most),
//   the one nearest the point, not the one nearest in depth (a pixel that
//   keeps its place takes its own last value, whatever its neighbours held);
// - its texel's where the reflections' filter took it from the rays around
//   it (texel());
// - FAR: not known.
// Only the first is kept in the history as a ray's own. On the direct
// opaque path, the resolve stores the ray distance offset by the primary
// surface's view depth (HIT_MIRROR, mirror_distance).

// The last frame is looked up (nine texels) only where it is needed: at a
// pixel left without a hit distance, and, with the mask on, at a smooth
// reflective one.
//
// Sample one pixel per 16x16 tile on selected dispatches. RR_PROBE adds
// the full audit to the finish counters. Where a read depends on a condition,
// guard it with its own if: FXC evaluates both sides of && and ||.
//
// The responsivity mask (DLSS-RR guide 3.4.14; preset F reads it): 0, no
// effect, except on smooth reflective surfaces where the reflection has
// just changed: a surface newly in view, its normal changed (rain on a
// puddle), or its hit distance jumped by more than twice. Never more than
// 0.5; 0 wherever the last frame is not known (off the screen, after a
// reset, without motion vectors).
//
// The specular motion vectors (DLSS-RR guide 3.4.8): for each pixel, where
// what it reflects was on the last frame's screen, as a motion vector in the
// dispatch's own units and jitter convention, so that Ray Reconstruction
// reads them as it reads the title's. Given them, it uses them in place of
// the motion it works out from the hit distance and the camera's matrices
// (3.4.9). They add what those cannot tell it: a thing that moves by itself,
// seen in the mirror (a car passing over a wet road), a mirror that moves by
// itself (a passing car's flank, a car ahead driving away), and how a
// curved surface (a car's body) moves its reflection. A pixel's reflection
// is followed back to where the reflected point was in the last frame, as
// seen from where the surface was:
// - the surface, a quadric about the pixel: its normal curvatures across,
//   down and along both diagonals, from its depth (two pixels to each side,
//   else one, else one and two to one side: a silhouette, the screen's
//   edge), each the circle's through the pixel and the pair; not from its
//   normals, which carry the normal maps' detail (a rippled puddle is flat
//   to it). A principal curvature below 0.05/m (a 20 m radius) is none;
// - the surface, and the reflected thing where it is in view itself (its
//   hit point, along the mirror direction hit distance away, shows on the
//   screen at its own depth), moved by themselves where the title's motion
//   vectors there lead more than a pixel from where the camera's motion
//   alone would, or where their distance from the last frame's eye is out
//   of the span of that frame's distances around there (this pass's
//   history): in the world, along the view too;
// - the reflected thing where it is not in view (off the screen, behind
//   the camera, hidden behind something nearer): moved as the ray-tracing
//   instance the pixel's reflection ray hit moved between its transforms of
//   the last frame and this one (crate::rr::objects; instance_motion), not
//   under a layer;
// - the last frame's screen point, by Gauss-Newton steps, whose ray from the
//   last frame's eye (seen from the surface where it was) reflects off the
//   quadric through where the reflected thing was. The steps start from,
//   and where three do not settle to half a pixel stay at, the mirror
//   image's motion by the thin mirror equation, at the curvature across the
//   screen for x and down it for y. So a flat mirror that slides along
//   itself (a car's flank passing a building) keeps its image still, and a
//   curved one carries it as far as it bends;
// - the reflected point taken toward the surface as far as the surface is
//   rough (Frostbite's specular dominant direction factor; Lagarde and de
//   Rousiers, "Moving Frostbite to PBR", 2014): a rough surface's
//   reflection moves with the surface.
// An explicit miss keeps the distant image. Without a usable sample the
// motion follows the primary surface. The sky keeps the title's motion.
//
// Water and glass (crate::rr::layers): the title draws them after the
// G-buffer pass, so where either is in front of the G-buffer's surface (or
// of the sky) the pixel's surface is the layer's (layer_at): its depth,
// normal and roughness, a reflectance of F0 0.02 for water and 0.04 for
// glass, and its own rays' distance (layer_distance); behind a reflecting
// pane the room's diffuse albedo is darkened. As Foxhound's beer 0.13.0
// gives them, but for the water's normal, whose x is in the lower bits as
// the G-buffer's. The specular motion takes a layer as flat. Where glass
// has a different depth, reproject the pane itself as in Beer 0.13.2.

// The root signature is made in crate::rr::convert (version 1.1, static
// views written at the dispatch, volatile data): 55 constants at b0, then
// one table of t0-t18 and u0-u9 (u7 is only accessed with a nonzero seed;
// u8 and u9 only where words_pitch is set).

cbuffer Constants : register(b0)
{
    uint2 size;      // the render size
    uint flags;      // the bits below
    uint shift;      // a pixel's hit distance texel is pixel >> shift
    float2 tan_half; // tangents of half the field of view, across and down
    float2 planes;   // the near and far planes' distances along the view, near first
    float4 right;    // the camera's axes in the world (xyz)
    float4 up;
    float4 back;
    float2 mv_scale; // a motion vector's value to render pixels
    float2 mv_texel; // a render pixel's position to its motion vector texel's
    uint ticket;     // the hit distance copy's ticket: its marker holds it once the copy is written
    uint expected_sequence; // counter + 1, zero when unavailable
    float2 native_delta;    // audit only, before guide sign / MV flags
    float2 current_jitter;  // screen displacement in render pixels
    float2 history_delta;   // zero if already present in motion
    float4 previous_right;  // previous camera axes, w = relative eye offset
    float4 previous_up;
    float4 previous_back;
    float2 previous_tan;    // previous_*: given with PREV_DEPTH or SPECULAR_MV
    float2 previous_jitter;
    uint layers;            // the LAYER_ bits below (crate::rr::layers)
    float water_bias;       // the water's roughness bias of the frame
    uint words_pitch;       // the reflection trace's hit words' texels across (0: not bound; instance_motion)
    uint words_shift;       // and a pixel's texel is pixel >> words_shift
    uint finish_ticket;     // nonzero only with a paired material snapshot
    uint bias_ticket;       // current water pre-pass, zero without a reservation
    float toksvig;          // the strength of the normals' filter, 0 to 1 (toksvig_guides)
};

#define HIT 1u            // a hit distance copy (t4) and its marker (t5) are bound: write the hit distance
#define HIT_MIRROR 8192u  // with HIT: t4 holds surface view depth plus ray distance
#define DEPTH 2u          // depth_in is bound
#define DEPTH_INVERTED 4u // the far plane is depth 0
#define ALBEDO_DECODE 8u  // albedo_in is read through a UNORM view: decode sRGB here
#define CAMERA 16u        // the camera's axes and planes are given
#define SPECULAR_SHIFT 5  // bits 5 and 6: 0 F0, 1 EnvBRDFApprox (Karis), 2 EnvBRDFApprox2 (NVIDIA)
#define VECTORS 128u      // vectors_in is bound
#define HISTORY 256u      // history_in holds the last frame's (crate::rr::convert::history_pick)
#define RESPONSIVITY 512u // write the responsivity mask
#define PHASE 1024u       // compare capture and dispatch sequences for 2x2 samples
#define PREV_DEPTH 2048u  // predict previous view depth on static surfaces
#define SPECULAR_MV 4096u // write the specular motion vectors (set only with HIT, DEPTH, CAMERA, VECTORS at the
                          // render size and the last frame's camera)

// The constant `layers` (crate::rr::convert::layer_words):
#define LAYER_WATER 1u      // water_in, water_depth_in and water_hit_in are bound
#define LAYER_WATER_RAYS 2u // with LAYER_WATER: water_rays_in too
#define LAYER_GLASS 4u      // glass_in and glass_hit_in are bound
#define LAYER_GLASS_RAYS 8u // with LAYER_GLASS: glass_rays_in too
#define WATER_FOOTPRINT 16u // use the seeded water ray footprint

Texture2D<float4> albedo_in : register(t0);
Texture2D<float4> normals_in : register(t1);
Texture2D<float4> specular_in : register(t2);
Texture2D<float> depth_in : register(t3);
Texture2D<float4> hit_in : register(t4);
Buffer<uint> hit_marker : register(t5);
Texture2D<float4> vectors_in : register(t6);
Texture2D<float4> history_in : register(t7);
// The water's surface (octahedral normal in rgb, roughness in alpha's low six
// bits), its depth, its rays' distances (x) and their words.
Texture2D<float4> water_in : register(t8);
Texture2D<float> water_depth_in : register(t9);
Texture2D<float2> water_hit_in : register(t10);
Texture2D<uint> water_rays_in : register(t11);
// The glass layer (x: octahedral normal in the low 24 bits, roughness in bits
// 24-28; y: depth), its rays' distances (x) and their words.
Texture2D<uint2> glass_in : register(t12);
Texture2D<float2> glass_hit_in : register(t13);
Texture2D<uint> glass_rays_in : register(t14);
// CS_GenerateMaterialMasks: packed specular normal, direct roughness, and
// the stencil the same invocation wrote, before either can be reused.
Texture2D<float4> finish_in : register(t15);
Texture2D<uint> material_in : register(t16);
Buffer<uint> finish_marker : register(t17);
Buffer<uint> bias_marker : register(t18);
RWTexture2D<float4> albedo_out : register(u0);
RWTexture2D<float4> specular_out : register(u1);
RWTexture2D<float4> normals_out : register(u2);
RWTexture2D<float> hit_out : register(u3);
RWTexture2D<float4> history_out : register(u4);
RWTexture2D<float> responsivity_out : register(u5);
RWTexture2D<float2> specular_mv_out : register(u6);
RWByteAddressBuffer probe_counts : register(u7);
// The reflection trace's hit words, three a texel (read only), and the
// instances' pairs of transforms: the count, then 24 words an instance, its
// 3x4 transform now and the last frame's (crate::rr::objects).
RWStructuredBuffer<uint> hit_words : register(u8);
RWStructuredBuffer<uint> instance_pairs : register(u9);

void count_probe(uint i)
{
    uint ignored;
    probe_counts.InterlockedAdd(4u * i, 1u, ignored);
}

// The history, a texel a render pixel: x the hit distance (0 none, above 0
// the pixel's own ray's, below 0 taken from elsewhere: a neighbour, the
// frame before or the filter's fill), y the view distance (0 the sky,
// below 0 not known), zw the octahedral normal.

// FP16's largest: the sky's hit distance (DLSS-RR guide 3.4.9).
static const float FAR = 65504.0;

float3 srgb_to_linear(float3 c)
{
    float3 low = c / 12.92;
    float3 high = pow((c + 0.055) / 1.055, 2.4);
    return lerp(high, low, (float3)(c <= 0.04045));
}

// An octahedral normal in 24 bits, 12 for each coordinate (x low), world
// space: the glass layer's.
float3 oct_bits(uint p)
{
    float2 e = float2(p & 0xfffu, (p >> 12) & 0xfffu) * (2.0 / 4095.0) - 1.0;
    float3 n = float3(e, 1.0 - abs(e.x) - abs(e.y));
    float t = saturate(-n.z);
    n.x += n.x >= 0.0 ? -t : t;
    n.y += n.y >= 0.0 ? -t : t;
    float l = dot(n, n);
    return l > 1e-8 ? n * rsqrt(l) : float3(0.0, 0.0, 1.0);
}

// The G-buffer's normal: 24 bits over green, blue and alpha (oct_bits). The
// water's, over red, green and blue.
float3 oct24(float3 gba)
{
    uint3 b = (uint3)(saturate(gba) * 255.0 + 0.5);
    return oct_bits(b.x | (b.y << 8) | (b.z << 16));
}

// A unit vector to octahedral coordinates and back, for the history.
float2 oct_encode(float3 n)
{
    n /= max(abs(n.x) + abs(n.y) + abs(n.z), 1e-8);
    float2 e = n.xy;
    if (n.z < 0.0)
    {
        float sx = e.x >= 0.0 ? 1.0 : -1.0;
        float sy = e.y >= 0.0 ? 1.0 : -1.0;
        e = float2((1.0 - abs(n.y)) * sx, (1.0 - abs(n.x)) * sy);
    }
    return e;
}

float3 oct_decode(float2 e)
{
    float3 n = float3(e, 1.0 - abs(e.x) - abs(e.y));
    float t = saturate(-n.z);
    n.x += n.x >= 0.0 ? -t : t;
    n.y += n.y >= 0.0 ? -t : t;
    float l = dot(n, n);
    return l > 1e-8 ? n * rsqrt(l) : float3(0.0, 0.0, 1.0);
}

// Karis's EnvBRDFApprox (the mobile fit), as sov87 proposes it: perceptual
// roughness.
float3 env_brdf_approx(float3 f0, float roughness, float nov)
{
    const float4 c0 = float4(-1.0, -0.0275, -0.572, 0.022);
    const float4 c1 = float4(1.0, 0.0425, 1.04, -0.04);
    float4 r = roughness * c0 + c1;
    float a004 = min(r.x * r.x, exp2(-9.28 * nov)) * r.x + r.y;
    float2 ab = float2(-1.04, 1.04) * a004 + r.zw;
    return saturate(f0 * ab.x + saturate(50.0 * f0.g) * ab.y);
}

// NVIDIA's reference (DLSS-RR guide, appendix), as printed there: alpha is
// roughness squared.
float3 env_brdf_approx2(float3 SpecularColor, float alpha, float NoV)
{
    NoV = abs(NoV);
    float4 X;
    X.x = 1.f;
    X.y = NoV;
    X.z = NoV * NoV;
    X.w = NoV * X.z;
    float4 Y;
    Y.x = 1.f;
    Y.y = alpha;
    Y.z = alpha * alpha;
    Y.w = alpha * Y.z;
    float2x2 M1 = float2x2(0.99044f, -1.28514f, 1.29678f, -0.755907f);
    float3x3 M2 = float3x3(1.f, 2.92338f, 59.4188f, 20.3225f, -27.0302f, 222.592f, 121.563f, 626.13f, 316.627f);
    float2x2 M3 = float2x2(0.0365463f, 3.32707f, 9.0632f, -9.04756f);
    float3x3 M4 = float3x3(1.f, 3.59685f, -1.36772f, 9.04401f, -16.3174f, 9.22949f, 5.56589f, 19.7886f, -20.2123f);
    float bias = dot(mul(M1, X.xy), Y.xy) * rcp(dot(mul(M2, X.xyw), Y.xyw));
    float scale = dot(mul(M3, X.xy), Y.xy) * rcp(dot(mul(M4, X.xzw), Y.xyw));
    bias *= saturate(SpecularColor.g * 50);
    return mad(SpecularColor, max(0, scale), max(0, bias));
}

// Depth as rz: 1 at the near plane, 0 at the far one.
float rz_of(float d)
{
    return (flags & DEPTH_INVERTED) != 0u ? d : 1.0 - d;
}

// The distance along the view of rz.
float view_distance(float rz)
{
    return planes.x * planes.y / (planes.x + saturate(rz) * (planes.y - planes.x));
}

// From the eye through the point `at` (in pixels) of the screen: one along
// the view, so that a surface at view distance z is at z times it.
float3 eye_ray(float2 at)
{
    at -= current_jitter;
    float2 ndc = float2(at.x / (float)size.x * 2.0 - 1.0, 1.0 - at.y / (float)size.y * 2.0);
    return ndc.x * tan_half.x * right.xyz + ndc.y * tan_half.y * up.xyz - back.xyz;
}

// A pixel's surface: whether it is one (not the sky), its view distance,
// its position from the eye and its normal. Needs DEPTH and CAMERA.
struct Surface
{
    bool ok;
    float distance;
    float3 position;
    float3 normal;
};

Surface surface_at_depth(int2 q, float rz)
{
    Surface s;
    s.ok = rz > 0.0;
    s.distance = view_distance(rz);
    s.position = s.distance * eye_ray((float2)q + 0.5);
    s.normal = oct24(normals_in.Load(int3(q, 0)).yzw);
    return s;
}

Surface surface_at(int2 q)
{
    return surface_at_depth(q, rz_of(depth_in.Load(int3(q, 0))));
}

// How surely o is on c's surface, 0 to 1: o lies on c's plane (within 3%
// of c's distance, 5 cm at least) and faces as c does.
float alike(Surface c, Surface o)
{
    float off_plane = abs(dot(c.normal, o.position - c.position));
    float on_plane = saturate(1.0 - off_plane / max(0.03 * c.distance, 0.05));
    float facing = saturate((dot(c.normal, o.normal) - 0.8) / 0.2);
    return on_plane * facing;
}

// The direct opaque resolve uses a depth proxy for reprojection. Against
// the trace's own ray T, subtracting the surface view depth recovers the
// distance along the normalized reflection ray, even off axis. Multiplying
// again by the eye ray's length overestimates it toward the screen edges.
// Shift is zero here. Use the source texel's depth, including on borrowed
// hits. Keep the far sentinel and reject missing or nonpositive distances.
float mirror_distance(float z, float rz)
{
    float d = 0.0;
    if ((flags & (DEPTH | CAMERA)) == (DEPTH | CAMERA) && rz > 0.0)
        d = z - view_distance(rz);
    if (z >= FAR)
        d = FAR;
    return d > 1e-3 ? min(d, FAR) : 0.0;
}

// What texel t of the copy holds: 0 no sample (zero, not a number, outside
// the texels in use), FAR a ray that left the scene (FAR or more), else a
// hit's distance; and whether it is the texel's own ray's (`own`). While Ray
// Reconstruction takes the frames the reflections' filters store a ray's own
// distance below 0, and one they took from the rays around it, or none,
// above 0 (larp-shader's code.rs: the sign of the filters' hit distance).
// With HIT_MIRROR the texel holds a depth proxy, below 0 where the
// pixel has a ray this frame (the title's own sign: code.rs, "Raw
// reflections at GI Ultra"), and its caller converts the depth with mirror_distance.
float texel(int2 t, int2 valid, out bool own)
{
    float d = 0.0;
    own = false;
    if (all(t >= 0) && all(t < valid))
    {
        float x = hit_in.Load(int3(t, 0)).x;
        // A number (not a NaN) away from zero.
        if ((asuint(x) & 0x7fffffffu) <= 0x7f800000u && abs(x) > 1e-3)
        {
            d = min(abs(x), FAR);
            own = x < 0.0;
        }
    }
    return d;
}

// Half-rate RaytraceVBuffer, e.g. 41d9434155880e8a and 6d7fe7745ab9c6d8.
// The frame selects a rotation of each cell's own starting offset. Use
// unsigned 32-bit wrap throughout. A filtered texel can have other
// contributors, so this remains an opt-in surface test.
int2 trace_pixel(int2 cell, int2 rotation)
{
    uint2 origin = uint2(cell) * 2u;
    uint y = 1013904223u + origin.y * 1664525u;
    uint x = 1013904223u + (y + origin.x) * 1664525u;
    y += x * 1664525u;
    y ^= y >> 16u;
    x = ((x >> 16u) ^ x) + y * 1664525u;
    y += x * 1664525u;
    uint2 h = uint2(x, y);
    return int2(origin + ((((h >> 16u) ^ h) + uint2(rotation)) & 1u));
}

// Check the inferred source before reading its depth or normal. At an
// odd edge, clamping a missing pixel would attribute it to another ray.
bool accepts_sample(int2 p, int2 t, Surface c, int2 rotation)
{
    int2 source = trace_pixel(t, rotation);
    if (any(source >= (int2)size))
        return false;
    if (all(source == p))
        return true;
    Surface owner = surface_at(source);
    return owner.ok && alike(c, owner) > 0.25;
}

// Prefer a neighbour on c's surface, of a ray of its own. Without a verified
// rotation, retain the original nearest-pixel test.
float from_neighbour(int2 p, int2 t, int2 valid, Surface c, bool phased, int2 phase_xy)
{
    float best = 0.0;
    float best_weight = 0.25;
    [unroll] for (int y = -1; y <= 1; ++y)
    {
        [unroll] for (int x = -1; x <= 1; ++x)
        {
            if (x == 0 && y == 0)
                continue;
            int2 q = t + int2(x, y);
            bool own;
            float d = texel(q, valid, own);
            if (d == 0.0 || !own)
                continue;
            int2 low = q << (int)shift;
            int2 high = min(((q + 1) << (int)shift) - 1, (int2)size - 1);
            int2 source = clamp(p, low, high);
            [branch] if (phased)
            {
                source = trace_pixel(q, phase_xy);
                if (any(source >= (int2)size))
                    continue;
            }
            float rz = rz_of(depth_in.Load(int3(source, 0)));
            [branch] if ((flags & HIT_MIRROR) != 0u)
                d = mirror_distance(d, rz);
            if (d == 0.0 || !(rz > 0.0))
                continue;
            Surface o = surface_at_depth(source, rz);
            float weight = alike(c, o) / (1.0 + 0.5 * (float)(x * x + y * y));
            if (weight > best_weight)
            {
                best_weight = weight;
                best = d;
            }
        }
    }
    return best;
}

// The pixel's motion to where it was in the last frame, in render pixels.
float2 motion(int2 p)
{
    uint2 dims;
    vectors_in.GetDimensions(dims.x, dims.y);
    int2 t = clamp(int2(((float2)p + 0.5) * mv_texel), int2(0, 0), (int2)dims - 1);
    float2 v = vectors_in.Load(int3(t, 0)).xy * mv_scale;
    return all((asuint(v) & 0x7fffffffu) < 0x7f800000u) ? v : 0.0;
}

// The output is RG16F. Check both components in the dispatch's units,
// including overflow on conversion to half. Bit tests also catch NaNs
// under fast math. Fall back to the surface vector, then zero.
float2 motion_for_rr(float2 pixels, float2 surface)
{
    float2 v = pixels / mv_scale;
    if (all((asuint(v) & 0x7fffffffu) <= asuint(FAR)))
        return v;
    v = surface / mv_scale;
    return all((asuint(v) & 0x7fffffffu) <= asuint(FAR)) ? v : 0.0;
}

// What the last frame had where this pixel was.
struct Past
{
    bool on_screen; // it was on the screen
    bool unknown;   // a texel there is not known
    bool same;      // a texel there is of this surface (its distance)
    float facing;   // the most alike normal of those, as a cosine
    float hit;      // the hit distance taken from there (past_at): 0 none
};

// The last frame not looked up.
Past no_past()
{
    Past r;
    r.on_screen = false;
    r.unknown = true;
    r.same = false;
    r.facing = -1.0;
    r.hit = 0.0;
    return r;
}

// Use the previous camera only when its static projection agrees
// with measured motion. Moving geometry retains the original depth test.
float expected_depth(float2 at, Surface c, out float tolerance)
{
    tolerance = 0.1 * c.distance + 0.3;
    if ((flags & PREV_DEPTH) != 0u)
    {
        float4 local = float4(c.position, 1.0);
        float z = -dot(previous_back, local);
        if (z > 1e-4)
        {
            float2 xy = float2(dot(previous_right, local), -dot(previous_up, local));
            float2 projected = (0.5 + 0.5 * xy / (previous_tan * z)) * (float2)size + previous_jitter;
            float2 error = projected - at;
            if (dot(error, error) <= 1.0)
            {
                tolerance = 0.03 * z + 0.08;
                return z;
            }
        }
    }
    return c.distance;
}

#ifdef RR_PROBE
// Vote only on unambiguous matches. Use previous depth and normal,
// independent of specular hit or whether the pixel needed hole filling.
float history_error(float2 at, Surface c, float expected)
{
    if (!all(at >= 0.0) || !all(at < (float2)size))
        return 2.0;
    float4 h = history_in.Load(int3(int2(floor(at)), 0));
    if (!(h.y > 0.0))
        return 2.0;
    return min(1.0, abs(h.y - expected) / max(0.1, expected))
         + 1.0 - saturate(dot(oct_decode(h.zw), c.normal));
}

void vote_jitter(float2 base_at, Surface c)
{
    if (dot(native_delta, native_delta) < 0.0625)
        return;
    float tolerance;
    float expected = expected_depth(base_at + history_delta, c, tolerance);
    float a = history_error(base_at + native_delta, c, expected);
    float b = history_error(base_at - native_delta, c, expected);
    float d = history_error(base_at, c, expected);
    if (a < 0.1 && a + 0.002 < min(b, d))
        count_probe(13u);
    else if (b < 0.1 && b + 0.002 < min(a, d))
        count_probe(14u);
    else if (d < 0.1 && d + 0.002 < min(a, b))
        count_probe(15u);
}
#endif

// The last frame around the point `at` (in pixels), for a pixel of surface
// c. Its hit distance: of the nine texels there, those on c's surface
// (distance and normal) that hold a sample of that frame's own ray (above 0:
// one taken from elsewhere, kept below 0, is never taken again) are the
// candidates;
// the one whose centre is nearest `at` is taken, of two as near the one
// nearer in depth.
Past past_at(float2 at, Surface c)
{
    Past r;
    r.on_screen = all(at >= 0.0) && all(at < (float2)size);
    r.unknown = false;
    r.same = false;
    r.facing = -1.0;
    r.hit = 0.0;
    if (r.on_screen)
    {
        float tolerance;
        float expected = expected_depth(at, c, tolerance);
        int2 centre = int2(floor(at));
        float nearest = 1e30;
        float nearest_off = 1e30;
        [unroll] for (int y = -1; y <= 1; ++y)
        {
            [unroll] for (int x = -1; x <= 1; ++x)
            {
                int2 q = clamp(centre + int2(x, y), int2(0, 0), (int2)size - 1);
                float4 h = history_in.Load(int3(q, 0));
                if (h.y < 0.0)
                {
                    r.unknown = true;
                    continue;
                }
                if (h.y == 0.0)
                    continue;
                float off = abs(h.y - expected) / tolerance;
                if (!(off <= 1.0))
                    continue;
                r.same = true;
                float cosine = dot(oct_decode(h.zw), c.normal);
                r.facing = max(r.facing, cosine);
                if (cosine >= 0.8 && h.x > 0.0)
                {
                    float2 d = (float2)q + 0.5 - at;
                    float away = dot(d, d);
                    if (away < nearest || (away == nearest && off < nearest_off))
                    {
                        nearest = away;
                        nearest_off = off;
                        r.hit = h.x;
                    }
                }
            }
        }
    }
    return r;
}

// How far the mask may respond at a pixel, 0 to 1: smooth (fully below a
// roughness of 0.2, not from 0.5 up) and reflective (fully from a specular
// albedo of 0.04 up).
float reflectivity(float roughness, float3 specular)
{
    return saturate((0.5 - roughness) / 0.3) * saturate(dot(specular, float3(0.2126, 0.7152, 0.0722)) / 0.04);
}

// The responsivity at a pixel that reflects that much (reflectivity), from
// what it was last frame (`hit` this frame's, `measured` whether from its
// own texel).
float responsiveness(Past past, float reflective, float roughness, float hit, bool measured)
{
    float mirror = saturate((0.3 - roughness) / 0.2);
    float change = 0.0;
    if (past.on_screen)
    {
        if (!past.same)
        {
            // Newly in view, unless the last frame is not known there.
            change = past.unknown ? 0.0 : 1.0;
        }
        else
        {
            // Its normal moved more than 8 degrees (ripples), or its hit
            // distance changed more than twice (or a hit became a miss).
            float ripple = saturate((0.99 - past.facing) / 0.04) * mirror;
            float jump = 0.0;
            if (measured && past.hit > 0.0)
            {
                bool was_miss = past.hit >= FAR;
                bool is_miss = hit >= FAR;
                float ratio = abs(log2(max(hit, 1e-3) / max(past.hit, 1e-3)));
                jump = (was_miss != is_miss) ? 1.0 : ((was_miss && is_miss) ? 0.0 : saturate((ratio - 1.0) / 2.0));
                jump *= mirror;
            }
            change = max(ripple, jump);
        }
    }
    return 0.5 * reflective * change;
}

// Where a point (from this frame's eye, in the world's axes) was on the
// last frame's screen had it kept its place, in pixels; false where it is
// behind that frame's eye. As expected_depth projects.
bool previous_pixel(float3 x, out float2 at)
{
    float4 local = float4(x, 1.0);
    float z = -dot(previous_back, local);
    bool ahead = z > 1e-4;
    float2 xy = float2(dot(previous_right, local), -dot(previous_up, local));
    at = ahead ? (0.5 + 0.5 * xy / (previous_tan * max(z, 1e-4))) * (float2)size + previous_jitter : float2(0.0, 0.0);
    return ahead;
}

// Where a point (from the eye) is on this frame's screen, in pixels, and
// its distance along the view; false behind the eye. eye_ray's inverse.
bool current_pixel(float3 x, out float2 at, out float z)
{
    z = -dot(back.xyz, x);
    bool ahead = z > 1e-4;
    float2 xy = float2(dot(right.xyz, x), -dot(up.xyz, x));
    at = ahead ? (0.5 + 0.5 * xy / (tan_half * max(z, 1e-4))) * (float2)size + current_jitter : float2(0.0, 0.0);
    return ahead;
}

// The last frame's eye, from this frame's (in the world's axes): the rows
// hold this frame's eye along the last frame's axes.
float3 previous_eye()
{
    return -(previous_right.w * previous_right.xyz + previous_up.w * previous_up.xyz
             + previous_back.w * previous_back.xyz);
}

// From the last frame's eye through the point `at` (in pixels) of its
// screen: one along its view (previous_pixel's inverse, as eye_ray is
// current_pixel's).
float3 previous_eye_ray(float2 at)
{
    at -= previous_jitter;
    float2 ndc = float2(at.x / (float)size.x * 2.0 - 1.0, 1.0 - at.y / (float)size.y * 2.0);
    return ndc.x * previous_tan.x * previous_right.xyz + ndc.y * previous_tan.y * previous_up.xyz - previous_back.xyz;
}

// The last frame's distance along its view at the point `at` (in pixels)
// of its screen, from the history: between the four texels around the
// point (the screen's last ones repeated past its edge), perspective-correct
// (1/z: exact on a plane), where all four hold one (not the sky, known)
// within 5% of each other; 0 where they do not (an edge), the point is off
// the screen or there is no last frame. `span`: the least and the most of
// the four, where the distance is not 0.
float previous_distance(float2 at, out float2 span)
{
    float z = 0.0;
    span = float2(0.0, 0.0);
    float2 a = at - 0.5;
    int2 q = int2(floor(a));
    [branch] if ((flags & HISTORY) != 0u && all(at >= 0.0) && all(at < (float2)size))
    {
        int2 q0 = max(q, int2(0, 0));
        int2 q1 = min(q + 1, (int2)size - 1);
        float4 d = float4(history_in.Load(int3(q0, 0)).y, history_in.Load(int3(q1.x, q0.y, 0)).y,
                          history_in.Load(int3(q0.x, q1.y, 0)).y, history_in.Load(int3(q1, 0)).y);
        float lo = min(min(d.x, d.y), min(d.z, d.w));
        float hi = max(max(d.x, d.y), max(d.z, d.w));
        if (lo > 0.0 && hi <= 1.05 * lo)
        {
            float2 f = a - (float2)q;
            float4 w = float4((1.0 - f.x) * (1.0 - f.y), f.x * (1.0 - f.y), (1.0 - f.x) * f.y, f.x * f.y);
            z = 1.0 / dot(w, 1.0 / d);
            span = float2(lo, hi);
        }
    }
    return z;
}

// What the thing seen at a pixel moved by itself since the last frame, in
// the world (from its place now to its last one): where its motion vector
// (`mv`, at the pixel's centre `centre`) leads on the last frame's screen,
// at the distance along that frame's view the history holds there
// (previous_distance), less its place `x` (from the eye). 0 where that is
// less than a pixel across the screen and nothing along the view: x's
// distance from the last frame's eye within the span of the four texels
// there, give or take the history's precision (0.2% and a centimetre); or
// x was behind the last frame's eye. The span, not the distance between
// the four: on a surface seen at a glancing angle the distance changes by
// a few per cent from one pixel to the next, so a fraction of a pixel
// between the title's motion vectors and this camera, or a surface less
// flat than a plane between the four, moves that distance by more than the
// precision. (Compared with it, in two runs of December 19 standing where
// the game loads, one in seven of the pixels given a mirror image's vector
// moved along the view, and almost none across the screen.) Where the
// history holds no distance there, or one further from x's than a frame's
// motion (10% and 30 cm), x's own: the motion across the view alone. For
// the audit: the motion across the screen (`shown`, in pixels) and whether
// it moved along the view (`deep`).
float3 moved_by_itself(float2 centre, float2 mv, float3 x, out float2 shown, out bool deep)
{
    float3 moved = float3(0.0, 0.0, 0.0);
    shown = float2(0.0, 0.0);
    deep = false;
    float2 still;
    [branch] if (previous_pixel(x, still))
    {
        float z = -dot(previous_back, float4(x, 1.0));
        float2 at = centre + mv + history_delta;
        shown = at - still;
        float2 span;
        float d = previous_distance(at, span);
        float t = z;
        if (d > 0.0 && abs(d - z) <= 0.1 * z + 0.3)
        {
            t = d;
            float allowance = 0.002 * z + 0.01;
            deep = z < span.x - allowance || z > span.y + allowance;
        }
        if (dot(shown, shown) > 1.0 || deep)
            moved = previous_eye() + t * previous_eye_ray(at) - x;
    }
    return moved;
}

// What the thing at h (from the eye) moved by itself (moved_by_itself),
// where it is in view (`seen`): on the screen, at its own depth. 0 where it
// is not. For the audit: `hidden`, on the screen behind something nearer,
// and `cover_moving`, that moved by itself.
float3 own_motion(float3 h, out bool seen, out bool hidden, out bool cover_moving)
{
    seen = false;
    hidden = false;
    cover_moving = false;
    float3 moved = float3(0.0, 0.0, 0.0);
    float2 at;
    float z;
    bool ahead = current_pixel(h, at, z);
    [branch] if (ahead && all(at >= 0.0) && all(at < (float2)size))
    {
        int2 q = int2(at);
        Surface s = surface_at(q);
        // The ray-traced scene's shapes are not the drawn ones to the
        // centimetre (other levels of detail): 3%, 10 cm at least.
        float tolerance = 0.03 * z + 0.1;
        seen = s.ok && abs(s.distance - z) <= tolerance;
        float2 shown;
        bool deep;
        [branch] if (seen)
        {
            moved = moved_by_itself((float2)q + 0.5, motion(q), s.position, shown, deep);
        }
#ifdef RR_PROBE
        hidden = s.ok && s.distance < z - tolerance;
        [branch] if (hidden)
        {
            cover_moving = any(moved_by_itself((float2)q + 0.5, motion(q), s.position, shown, deep) != 0.0);
        }
#endif
    }
    return moved;
}

// The surface at pixel q (surface_at), where it is on the screen and c's
// (alike).
bool on_surface(int2 q, Surface c, out Surface s)
{
    s.ok = false;
    s.distance = 0.0;
    s.position = c.position;
    s.normal = c.normal;
    bool on = false;
    [branch] if (all(q >= 0) && all(q < (int2)size))
    {
        s = surface_at(q);
        on = s.ok && alike(c, s) > 0.5;
    }
    return on;
}

// Below this (1/m, a radius of 20 m) a curvature is taken as none: the
// depth's own precision, two pixels apart, reads about that much on a plane.
static const float CURVE_FLAT = 0.05;

// The surface's normal curvature at c (1/m: above 0 where it bulges toward
// the eye) along the line through a and b (positions from the eye, on sides
// sa and sb of c: 1 or -1): the circle through c and both, its tilt at c
// free, so that a tilted normal (the normal maps' detail) cancels; exact on
// a sphere. Also the tangent direction measured (`along`, toward the side of
// 1). False where the pair spans too little.
bool circle(Surface c, float3 a, float3 b, float sa, float sb, out float k, out float3 along)
{
    float3 da = a - c.position;
    float3 db = b - c.position;
    float ha = dot(c.normal, da);
    float hb = dot(c.normal, db);
    float3 la = da - ha * c.normal;
    float3 lb = db - hb * c.normal;
    float ta = sa * length(la);
    float tb = sb * length(lb);
    float span = dot(da, da) * tb - dot(db, db) * ta;
    along = sa * la + sb * lb;
    bool spans = abs(span) > 0.01 * max(dot(da, da), dot(db, db)) * max(abs(ta), abs(tb));
    k = spans ? -2.0 * (ha * tb - hb * ta) / span : 0.0;
    return spans;
}

// The surface's normal curvature at pixel p (c) along the screen direction
// d (circle): from its depth two pixels to each side, else one, else one
// and two to one side (a silhouette, the screen's edge), where they are on
// c's surface; not from its normals, which carry the normal maps' detail (a
// rippled puddle is flat to it). False where it could not be measured.
bool directional(int2 p, Surface c, int2 d, out float k, out float3 along)
{
    k = 0.0;
    along = float3(0.0, 0.0, 0.0);
    Surface s2p;
    Surface s2m;
    bool b2p = on_surface(p + 2 * d, c, s2p);
    bool b2m = on_surface(p - 2 * d, c, s2m);
    // The pair, and their sides.
    float3 a = s2p.position;
    float3 b = s2m.position;
    float2 sides = float2(1.0, -1.0);
    bool paired = b2p && b2m;
    [branch] if (!paired)
    {
        Surface s1p;
        Surface s1m;
        bool b1p = on_surface(p + d, c, s1p);
        bool b1m = on_surface(p - d, c, s1m);
        paired = true;
        if (b1p && b1m)
        {
            a = s1p.position;
            b = s1m.position;
        }
        else if (b2p && b1p)
        {
            a = s1p.position;
            b = s2p.position;
            sides = float2(1.0, 1.0);
        }
        else if (b2m && b1m)
        {
            a = s1m.position;
            b = s2m.position;
            sides = float2(-1.0, -1.0);
        }
        else
            paired = false;
    }
    bool measured = false;
    if (paired)
        measured = circle(c, a, b, sides.x, sides.y, k, along);
    return measured;
}

// The surface around a pixel, for the mirror image's solve: a quadric,
// its height off the tangent plane -(L u^2 + 2 M u v + N v^2) / 2 at
// u t1 + v t2 (lmn: L, M, N), each principal curvature brought CURVE_FLAT
// nearer 0; and its normal curvatures across and down (`across`), each for
// the other where one is missing, 0 where both are.
struct Shape
{
    float3 t1;
    float3 t2;
    float3 lmn;
    float2 across;
};

// The surface around pixel p (c), from its normal curvatures across, down
// and along both diagonals (directional): least squares where three or
// more span the three terms, else L and N alone (two directions), else a
// sphere's (their mean).
Shape shape_at(int2 p, Surface c)
{
    Shape s;
    s.t1 = float3(0.0, 0.0, 0.0);
    bool based = false;
    float3x3 ata = (float3x3)0;
    float3 atk = float3(0.0, 0.0, 0.0);
    float rows = 0.0;
    float sum = 0.0;
    float2 across = float2(0.0, 0.0);
    bool2 got = bool2(false, false);
    [loop] for (int i = 0; i < 4; ++i)
    {
        int2 d = i == 0 ? int2(1, 0) : (i == 1 ? int2(0, 1) : (i == 2 ? int2(1, 1) : int2(1, -1)));
        float k;
        float3 along;
        bool measured = directional(p, c, d, k, along);
        if (i == 0)
        {
            across.x = k;
            got.x = measured;
        }
        else if (i == 1)
        {
            across.y = k;
            got.y = measured;
        }
        if (measured)
        {
            float3 t = along - dot(along, c.normal) * c.normal;
            if (!based)
            {
                s.t1 = t * rsqrt(max(dot(t, t), 1e-30));
                based = true;
            }
            float3 t2 = cross(c.normal, s.t1);
            float u = dot(t, s.t1);
            float v = dot(t, t2);
            float3 a = float3(u * u, 2.0 * u * v, v * v) / max(u * u + v * v, 1e-30);
            ata += float3x3(a * a.x, a * a.y, a * a.z);
            atk += a * k;
            rows += 1.0;
            sum += k;
        }
    }
    if (!got.x)
        across.x = got.y ? across.y : 0.0;
    if (!got.y)
        across.y = across.x;
    s.across = across;
    s.t2 = cross(c.normal, s.t1);
    float mean = rows > 0.0 ? sum / rows : 0.0;
    float3 lmn = float3(mean, 0.0, mean);
    float whole = determinant(ata);
    float two = ata[0][0] * ata[2][2] - ata[0][2] * ata[0][2];
    if (rows >= 3.0 && whole > 1e-4)
        lmn = float3(determinant(float3x3(atk, ata[1], ata[2])), determinant(float3x3(ata[0], atk, ata[2])),
                     determinant(float3x3(ata[0], ata[1], atk))) / whole;
    else if (rows >= 2.0 && two > 0.04)
        lmn = float3(ata[2][2] * atk.x - ata[0][2] * atk.z, 0.0, ata[0][0] * atk.z - ata[0][2] * atk.x) / two;
    // Each principal curvature CURVE_FLAT nearer 0, about the same axes.
    float middle = 0.5 * (lmn.x + lmn.z);
    float half_gap = 0.5 * (lmn.x - lmn.z);
    float radius = sqrt(half_gap * half_gap + lmn.y * lmn.y);
    float2 w = float2(middle + radius, middle - radius);
    w = sign(w) * max(abs(w) - CURVE_FLAT, 0.0);
    float2 turn = radius > 1e-8 ? float2(half_gap, lmn.y) / max(radius, 1e-8) : float2(1.0, 0.0);
    float m = 0.5 * (w.x + w.y);
    float h = 0.5 * (w.x - w.y);
    s.lmn = float3(m + h * turn.x, h * turn.y, m - h * turn.x);
    return s;
}

// A plane through c's point: a layer's surface (layer_at), whose neighbours'
// depths are of the surfaces behind it.
Shape flat_shape(Surface c)
{
    Shape s;
    float3 t = abs(c.normal.x) < 0.9 ? float3(1.0, 0.0, 0.0) : float3(0.0, 1.0, 0.0);
    t -= dot(t, c.normal) * c.normal;
    s.t1 = t * rsqrt(max(dot(t, t), 1e-30));
    s.t2 = cross(c.normal, s.t1);
    s.lmn = float3(0.0, 0.0, 0.0);
    s.across = float2(0.0, 0.0);
    return s;
}

// How far behind the surface the mirror image of a point `hit` metres in
// front of it stands, on a surface of curvature k (thin mirror: 1/hit -
// 1/image = -2k): `hit` on a plane, nearer on a bulge, farther in a hollow,
// at most twice `hit` (nearer the focus a hollow mirror turns the image).
float image_distance(float hit, float k)
{
    k = sign(k) * max(abs(k) - CURVE_FLAT, 0.0);
    return hit / max(1.0 + 2.0 * k * hit, 0.5);
}

// The solve's residual at the point `at` (in pixels) of the last frame's
// screen: from that frame's eye (`o`, from c's point, where the surface was
// then), along its ray through `at` to the surface's quadric (shape_at,
// about c's point, its normal there n), reflected there: what of `target`
// (from c's point) is off that reflected ray (`e`). False where the ray
// misses the quadric's plane or meets it behind the eye.
bool residual(float2 at, float3 o, float3 n, Shape s, float3 target, out float3 e)
{
    float3 d = normalize(previous_eye_ray(at));
    float dn = dot(d, n);
    float on = dot(o, n);
    bool meets = abs(dn) > 1e-6;
    float t = meets ? -on / dn : 0.0;
    [unroll] for (int i = 0; i < 3; ++i)
    {
        float3 y = o + t * d;
        float2 uv = float2(dot(y, s.t1), dot(y, s.t2));
        float h = -0.5 * (s.lmn.x * uv.x * uv.x + 2.0 * s.lmn.y * uv.x * uv.y + s.lmn.z * uv.y * uv.y);
        t = meets ? (h - on) / dn : 0.0;
    }
    float3 y = o + t * d;
    float2 uv = float2(dot(y, s.t1), dot(y, s.t2));
    float2 g = float2(s.lmn.x * uv.x + s.lmn.y * uv.y, s.lmn.y * uv.x + s.lmn.z * uv.y);
    float3 r = reflect(d, normalize(n + g.x * s.t1 + g.y * s.t2));
    float3 w = target - y;
    e = w - dot(w, r) * r;
    return meets && t > 0.0;
}

// How a pixel's specular motion vector was found, for the audit: `how`, 0
// the surface's motion alone, 1 the mirror image's, 2 with its hit point
// in view, 3 and that moved by itself; whether the surface moved by itself
// (`moving`), across the screen (`shown`, in pixels, beyond the camera's
// motion) and along the view (`deep`); whether the hit point was on the
// screen behind something nearer (`hidden`) that moved by itself
// (`cover_moving`); whether the solve settled (`solved`); whether the hit
// point was not in view and its instance moved (`instance`).
struct Found
{
    uint how;
    bool moving;
    float2 shown;
    bool deep;
    bool hidden;
    bool cover_moving;
    bool solved;
    bool instance;
};

// Four words of the instances' pairs from word i.
float4 pair_row(uint i)
{
    return asfloat(uint4(instance_pairs[i], instance_pairs[i + 1u], instance_pairs[i + 2u], instance_pairs[i + 3u]));
}

// In the alternate layout the trace clears the second word and can leave
// the flags intact. Never pair that word with the previous occupant's flags.
// Also skip the sentinel geometry, the invalid index and scene 0 hits.
bool regular_hit(uint record, uint marks)
{
    return record != 0u && (record & 1023u) != 1023u && (record >> 17u) != 32767u
        && (marks & 0xa0000000u) == 0x80000000u;
}

#ifdef RR_PROBE
// Mirror audit only. Twelve error bins per candidate, in parts per thousand:
// <=1, <=2, <=4, ..., <=1024, overflow. See convert/probe.rs. The guide
// always uses mirror_distance. No frame changes the formula for the next.
uint mirror_bin(float estimate, float reference)
{
    float error = abs(estimate - reference) * (1000.0 / reference);
    return min(11u, (uint)ceil(log2(max(1.0, error))));
}

void audit_mirror(int2 p, float3 position, float unscaled)
{
    // Only the ordinary full-resolution opaque trace (6d7fe7745ab9c6d8).
    // Its first word holds the magnitude of the committed ray parameter
    // in bits 0..14, with an unrelated flag in bit 15.
    if (words_pitch != size.x || words_shift != 0u || shift != 0u)
        return;
    uint at = 3u * ((uint)p.y * words_pitch + (uint)p.x);
    if (!regular_hit(hit_words[at + 1u], hit_words[at + 2u]))
        return;
    float ray_t = f16tof32(hit_words[at] & 0x7fffu);
    // The trace offsets the origin by roughly 0.0005 of the eye vector.
    // Keep the bias below about 0.5% and exclude infinities and sentinels.
    if (!(ray_t >= max(0.5, 0.1 * length(position)) && ray_t < FAR))
        return;
    // The caller supplies the current finite, positive hit before any fill.
    // Recompute the former candidate only in the audit shader.
    float scaled = min(unscaled * length(eye_ray((float2)p + 0.5)), FAR);
    float2 ndc = ((float2)p + 0.5) * (2.0 / (float2)size) - 1.0;
    float r2 = dot(ndc, ndc);
    uint ring = r2 < 0.16 ? 0u : (r2 < 0.64 ? 1u : 2u);
    uint base = 40u + 24u * ring;
    count_probe(base + mirror_bin(unscaled, ray_t));
    count_probe(base + 12u + mirror_bin(scaled, ray_t));
}
#endif

// What the thing at h (from the eye) that pixel p's reflection ray hit
// moved by itself, as moved_by_itself gives it: the motion of the
// ray-tracing instance the trace's hit words name at p's texel, between its
// transform now and the last frame's (crate::rr::objects). Those are from
// the eye in world axes, as h is, the last frame's from its own eye, so a
// point of the instance that was at `was` then is at was + previous_eye()
// from this eye. 0 where the words are not bound, the ray hit nothing, or
// the move is none or beyond 4 m.
float3 instance_motion(int2 p, float3 h)
{
    float3 moved = float3(0.0, 0.0, 0.0);
    [branch] if (words_pitch != 0u)
    {
        // (A texel past the words' rows reads 0: no hit.)
        uint2 t = (uint2)p >> words_shift;
        uint at = 3u * (t.y * words_pitch + min(t.x, words_pitch - 1u));
        uint record = hit_words[at + 1u];
        uint instance = record >> 17u;
        uint marks = hit_words[at + 2u];
        [branch] if (regular_hit(record, marks) && instance < instance_pairs[0])
        {
            uint i = 4u + 24u * instance;
            float4 n0 = pair_row(i);
            float4 n1 = pair_row(i + 4u);
            float4 n2 = pair_row(i + 8u);
            float4 b0 = pair_row(i + 12u);
            float4 b1 = pair_row(i + 16u);
            float4 b2 = pair_row(i + 20u);
            // The point in the instance's own space: the transform's
            // inverse (its rows' cofactors) of h less its translation.
            float3 c0 = cross(n1.xyz, n2.xyz);
            float volume = dot(n0.xyz, c0);
            float3 offset = h - float3(n0.w, n1.w, n2.w);
            float3 local = (c0 * offset.x + cross(n2.xyz, n0.xyz) * offset.y + cross(n0.xyz, n1.xyz) * offset.z) / volume;
            float3 was = float3(dot(b0.xyz, local) + b0.w, dot(b1.xyz, local) + b1.w, dot(b2.xyz, local) + b2.w);
            float3 step = was + previous_eye() - h;
            float reach = length(step);
            if (abs(volume) > 1e-12 && reach > 1e-4 * (1.0 + length(h)) && reach <= 4.0)
                moved = step;
        }
    }
    return moved;
}

// The specular motion vector at pixel p (surface c, a layer's taken as flat
// where `plane`), in render pixels as motion() gives them. Zero is unresolved:
// keep surface motion. A traced miss (FAR) still has a distant mirror image.
float2 specular_motion(int2 p, Surface c, bool plane, bool pane, float2 mv,
                       float roughness, float hit, bool measured, out Found found)
{
    found.how = 0u;
    found.moving = false;
    found.shown = float2(0.0, 0.0);
    found.deep = false;
    found.hidden = false;
    found.cover_moving = false;
    found.solved = false;
    found.instance = false;
    // Frostbite's specular dominant direction factor (alpha = roughness
    // squared): 1 on a mirror, 0.84 at a roughness of 0.5, 0 at 1.
    float alpha = roughness * roughness;
    float smooth = saturate(1.0 - alpha);
    float follow = smooth * (sqrt(smooth) + alpha);
    [branch] if (follow > 0.0 && hit > 0.0)
    {
        float3 ray = normalize(c.position);
        float2 centre = (float2)p + 0.5;
        Shape shape;
        [branch] if (plane)
            shape = flat_shape(c);
        else
            shape = shape_at(p, c);
        // A separate glass layer has no measured motion of its own. The
        // reflected object can still move independently.
        float3 surface = 0.0;
        [branch] if (!pane)
            surface = moved_by_itself(centre, mv, c.position, found.shown, found.deep);
        float3 thing = float3(0.0, 0.0, 0.0);
        uint how = 1u;
        // A borrowed distance can place the mirror image, but cannot
        // identify a moving object at this pixel or in this frame.
        [branch] if (measured && hit < FAR && roughness < 0.5 && dot(c.normal, ray) < 0.0)
        {
            float3 h = c.position + reflect(ray, c.normal) * hit;
            bool seen;
            thing = own_motion(h, seen, found.hidden, found.cover_moving);
            if (seen)
                how = any(thing != 0.0) ? 3u : 2u;
            // Not in view: the instance's (not a layer's pixel: the trace's
            // rays are the G-buffer surface's).
            [branch] if (!seen && !plane)
            {
                thing = instance_motion(p, h);
                found.instance = any(thing != 0.0);
            }
        }
        float3 relative = thing - surface;
        float3 was = c.position + surface;
        float3 o = previous_eye() - surface - c.position;
        float3 target = follow * (reflect(ray, c.normal) * hit + relative);
        float2 from;
        bool known = previous_pixel(was, from);
        // On an exact plane the ray to the reflected target intersects
        // the plane at the required specular point. Use its projection
        // directly, keeping the iterative path for grazing or invalid
        // intersections. Both the eye and target must face the same side.
        [branch] if (known && all(shape.lmn == 0.0))
        {
            float3 image_offset = reflect(target, c.normal);
            float3 dir = image_offset - o;
            float dn = dot(dir, c.normal);
            float2 projected;
            bool ahead = previous_pixel(was + image_offset, projected);
            float2 planar_mv = projected - centre - history_delta;
            if (ahead && dot(o, c.normal) * dot(target, c.normal) > 0.0
                && dn * dn > 1e-8 * dot(dir, dir) && all(abs(planar_mv) <= FAR * abs(mv_scale)))
            {
                found.how = how;
                found.moving = any(surface != 0.0);
                found.solved = true;
                return planar_mv;
            }
        }
        // The first guess for a quadric: move the mirror image with the
        // surface and by the reflected relative motion, scaled by the
        // image distance at the curvature across and down respectively.
        float3 mirrored = relative - 2.0 * dot(relative, c.normal) * c.normal;
        float2 image = float2(image_distance(hit, shape.across.x), image_distance(hit, shape.across.y));
        float2 to_x;
        float2 to_y;
        known = previous_pixel(was + follow * (ray * image.x + mirrored * (image.x / hit)), to_x) && known;
        known = previous_pixel(was + follow * (ray * image.y + mirrored * (image.y / hit)), to_y) && known;
        [branch] if (known)
        {
            float2 guess = mv + float2(to_x.x, to_y.y) - from;
            found.how = how;
            found.moving = any(surface != 0.0);
            // From there, Gauss-Newton steps to the last frame's screen
            // point whose ray, reflected off the surface's quadric where it
            // was, passes through where the reflected thing was (taken
            // toward the surface as far as it is rough): seen from the
            // surface, the last frame's eye moved by what the surface did.
            float2 at = centre + history_delta + guess;
            float2 step = float2(0.0, 0.0);
            bool steady = true;
            [loop] for (int i = 0; i < 3 && steady; ++i)
            {
                // The residual there, and half a pixel across and down.
                float3 e = float3(0.0, 0.0, 0.0);
                float3 ex = float3(0.0, 0.0, 0.0);
                float3 ey = float3(0.0, 0.0, 0.0);
                bool meets = true;
                [loop] for (int j = 0; j < 3; ++j)
                {
                    float3 r;
                    meets = residual(at + float2(j == 1 ? 0.5 : 0.0, j == 2 ? 0.5 : 0.0), o, c.normal, shape, target, r) && meets;
                    if (j == 0)
                        e = r;
                    else if (j == 1)
                        ex = r;
                    else
                        ey = r;
                }
                float3 jx = 2.0 * (ex - e);
                float3 jy = 2.0 * (ey - e);
                float xx = dot(jx, jx);
                float xy = dot(jx, jy);
                float yy = dot(jy, jy);
                float det = xx * yy - xy * xy;
                float2 g = float2(dot(jx, e), dot(jy, e));
                steady = meets && det > 1e-6 * (xx + yy) * (xx + yy);
                step = steady ? -float2(yy * g.x - xy * g.y, xx * g.y - xy * g.x) / det : float2(0.0, 0.0);
                steady = steady && dot(step, step) <= 64.0 * 64.0;
                at += steady ? step : float2(0.0, 0.0);
            }
            // Settled: its last step under half a pixel; else the guess.
            found.solved = steady && dot(step, step) <= 0.25;
            mv = found.solved ? at - centre - history_delta : guess;
        }
    }
    return mv;
}

// Water or glass in front of a pixel's G-buffer surface (crate::rr::layers):
// its depth as rz, its normal, roughness and reflectance (F0).
struct Layer
{
    bool on;
    bool glass;
    float rz;
    float3 normal;
    float roughness;
    float f0;
};

// Only the paired pre-pass can override the scalar. Reject stale slots,
// infinities, NaNs and biases outside the CPU path's [-1, 1] range.
float water_frame_bias()
{
    [branch] if (bias_ticket != 0u && bias_marker[0] == bias_ticket)
    {
        uint bits = bias_marker[1];
        if ((bits & 0x7fffffffu) <= 0x3f800000u)
            return asfloat(bits);
    }
    return water_bias;
}

// The water surface's roughness bits: alpha's low six.
uint water_mask(float4 w)
{
    return (uint)(saturate(w.a) * 255.0 + 0.5) & 63u;
}

// Match Lower::water_footprint. Use the same 12-bit octahedral chart
// for the filtered direction and unit normals for the variance.
uint water_oct12(float3 rgb)
{
    uint3 b = (uint3)(rgb * 255.0 + 0.5);
    return b.x | (b.y << 8) | (b.z << 16);
}

float2 water_coords(uint bits)
{
    return float2(bits & 4095u, bits >> 12);
}

// The centre and every nonzero-weight tap lie on the unfolded upper
// hemisphere. No fold is needed since (1024 + 256) * sqrt(2) < 2047.5.
float3 water_unit(float2 q)
{
    float2 d = q - 2047.5;
    float3 v = float3(d, 2047.5 - abs(d.x) - abs(d.y));
    return v * rsqrt(dot(v, v));
}

// Treat the two axes independently. Losing a pair returns its weight to
// the centre, so there is no one-sided pull at an edge. A zero border
// read cannot match the nonzero water code.
void water_pair(float4 a, float4 b, float alpha, float2 centre, float3 n,
                out float2 offset, out float3 first, out float second)
{
    float2 qa = water_coords(water_oct12(a.rgb));
    float2 qb = water_coords(water_oct12(b.rgb));
    float2 da = qa - centre;
    float2 db = qb - centre;
    float edge = max(dot(da, da), dot(db, db));
    float fade = saturate((65536.0 - edge) * (1.0 / 49152.0));
    float w = (a.a == alpha && b.a == alpha) ? 0.125 * fade : 0.0;
    offset = w * (da + db);
    float3 na = water_unit(qa) - n;
    float3 nb = water_unit(qb) - n;
    first = w * (na + nb);
    second = w * (dot(na, na) + dot(nb, nb));
}

void water_footprint(int2 p, float alpha, inout uint bits, inout uint code)
{
    float2 centre = water_coords(bits);
    float2 tilt = centre - 2047.5;
    if (dot(tilt, tilt) >= 1048576.0)
        return;
    float3 n = water_unit(centre);
    float2 oy, ox;
    float3 my, mx;
    float sy, sx;
    water_pair(water_in.Load(int3(p + int2(0, -1), 0)), water_in.Load(int3(p + int2(0, 1), 0)),
               alpha, centre, n, oy, my, sy);
    water_pair(water_in.Load(int3(p + int2(-1, 0), 0)), water_in.Load(int3(p + int2(1, 0), 0)),
               alpha, centre, n, ox, mx, sx);
    uint2 q = (uint2)(centre + round(oy + ox));
    bits = q.x | (q.y << 12);
    // E[|N-n|^2] - |E[N-n]|^2. Opposite tilts still have variance.
    // One third strength matches the two-tap correction when both taps
    // on one axis have the same small tilt and the other axis is flat.
    float3 mean = my + mx;
    float variance = max(0.0, sy + sx - dot(mean, mean));
    float r2 = (float)(code * code);
    float width = sqrt(sqrt(r2 * r2 + 5250987.0 * variance)); // 63^4 / 3
    code += (uint)round(clamp(width - (float)code, 0.0, 2.0));
}

// The layer in front of pixel p's G-buffer surface at rz (0: the sky), if
// one is: the water where its surface is drawn (a normal and roughness bits)
// and its depth is in front, the glass where its layer has a normal and its
// depth is in front; of the two, the nearer (the glass, as near).
Layer layer_at(int2 p, float rz)
{
    Layer l;
    l.on = false;
    l.glass = false;
    l.rz = rz;
    l.normal = float3(0.0, 0.0, 1.0);
    l.roughness = 1.0;
    l.f0 = 0.04;
    int3 p3 = int3(p, 0);
    float4 w = 0.0;
    uint mask = 0u;
    [branch] if ((layers & LAYER_WATER) != 0u)
    {
        w = water_in.Load(p3);
        float wrz = rz_of(water_depth_in.Load(p3));
        mask = water_mask(w);
        if (any(w.rgb) && mask != 0u && wrz > 0.0 && wrz >= rz * 0.999)
        {
            l.on = true;
            l.rz = wrz;
            l.f0 = 0.02;
        }
    }
    [branch] if ((layers & LAYER_GLASS) != 0u)
    {
        uint2 g = glass_in.Load(p3);
        float grz = rz_of(asfloat(g.y));
        if ((g.x & 0xffffffu) != 0u && grz > 0.0 && grz >= rz * 0.999 && (!l.on || grz >= l.rz))
        {
            l.on = true;
            l.glass = true;
            l.rz = grz;
            l.normal = oct_bits(g.x & 0xffffffu);
            l.roughness = (float)((g.x >> 24) & 31u) / 31.0;
            l.f0 = 0.04;
        }
    }
    // Decode once, and only when the water is the frontmost layer.
    [branch] if (l.on && !l.glass)
    {
        uint bits = water_oct12(w.rgb);
        [branch] if ((layers & WATER_FOOTPRINT) != 0u && mask <= 20u)
            water_footprint(p, w.a, bits, mask);
        l.normal = oct_bits(bits);
        l.roughness = saturate((float)mask / 63.0 + water_frame_bias());
    }
    return l;
}

// A layer's ray at texel t: its distance (below 0: it left the scene), and
// whether it was traced this frame with a distance: by its word where the
// words are bound (the water's: not all ones, bit 29 clear; the glass's: bit
// 31 set, bit 29 clear), else by its distance not being 0.
float layer_ray(int2 t, bool glass, out bool traced)
{
    float d;
    uint word = 0u;
    bool words;
    [branch] if (glass)
    {
        d = glass_hit_in.Load(int3(t, 0)).x;
        words = (layers & LAYER_GLASS_RAYS) != 0u;
        if (words)
            word = glass_rays_in.Load(int3(t, 0));
        traced = !words || (word & 0xa0000000u) == 0x80000000u;
    }
    else
    {
        d = water_hit_in.Load(int3(t, 0)).x;
        words = (layers & LAYER_WATER_RAYS) != 0u;
        if (words)
            word = water_rays_in.Load(int3(t, 0));
        traced = !words || (word != 0xffffffffu && (word & 0x20000000u) == 0u);
    }
    // Finite and not 0, by its bits (exponent all ones: infinite or NaN).
    traced = traced && d != 0.0 && (asuint(d) & 0x7f800000u) != 0x7f800000u;
    return d;
}

// The 24 texels around a layer's ray texel, nearest first.
static const int2 AROUND[24] = {
    int2(-1, 0), int2(1, 0), int2(0, -1), int2(0, 1),
    int2(-1, -1), int2(1, -1), int2(-1, 1), int2(1, 1),
    int2(-2, 0), int2(2, 0), int2(0, -2), int2(0, 2),
    int2(-2, -1), int2(-2, 1), int2(2, -1), int2(2, 1),
    int2(-1, -2), int2(1, -2), int2(-1, 2), int2(1, 2),
    int2(-2, -2), int2(2, -2), int2(-2, 2), int2(2, 2)
};

// A layer's rays' distance at pixel p (normal n): its texel's where its ray
// was traced this frame (`own`), else the nearest of the 24 texels around
// whose ray was, at a pixel of the layer (glass: facing within 18 degrees of
// n); FAR for a ray that left the scene, 0 for none. Beer's search.
float layer_distance(int2 p, bool glass, float3 n, out bool own)
{
    own = false;
    uint2 grid = uint2(0u, 0u);
    [branch] if (glass)
        glass_hit_in.GetDimensions(grid.x, grid.y);
    else
        water_hit_in.GetDimensions(grid.x, grid.y);
    if (any(grid == 0u))
        return 0.0;
    int2 centre = (int2)min((uint2)p * grid / size, grid - 1u);
    // A texel's pixels across: 1 at the render size, 2 at half of it.
    int2 step = (int2)max((size + grid / 2u) / grid, uint2(1u, 1u));
    float d = layer_ray(centre, glass, own);
    [branch] if (!own)
    {
        d = 0.0;
        [loop] for (uint i = 0u; i < 24u; ++i)
        {
            int2 t = centre + AROUND[i];
            int2 q = p + AROUND[i] * step;
            if (any(t < 0) || any(t >= (int2)grid) || any(q < 0) || any(q >= (int2)size))
                continue;
            bool traced;
            float o = layer_ray(t, glass, traced);
            [branch] if (traced)
            {
                bool of_layer;
                [branch] if (glass)
                {
                    uint2 g = glass_in.Load(int3(q, 0));
                    of_layer = (g.x & 0xffffffu) != 0u && rz_of(asfloat(g.y)) > 0.0;
                    if (of_layer)
                        of_layer = dot(n, oct_bits(g.x & 0xffffffu)) > 0.95;
                }
                else
                {
                    float4 w = water_in.Load(int3(q, 0));
                    of_layer = any(w.rgb) && water_mask(w) != 0u;
                }
                if (of_layer)
                {
                    d = o;
                    break;
                }
            }
        }
    }
    return d < 0.0 ? FAR : d;
}

float3 specular_albedo(int2 p, float3 f0, float3 n, float roughness)
{
    float3 specular = f0;
    uint mode = (flags >> SPECULAR_SHIFT) & 3u;
    if (mode != 0u && (flags & CAMERA) != 0u)
    {
        // N.V with V back along the ray through the pixel's centre, its
        // magnitude taken where a normal faces away (as NVIDIA's reference
        // takes it).
        float3 ray = normalize(eye_ray((float2)p + 0.5));
        float nov = min(abs(dot(n, -ray)), 1.0);
        specular = mode == 1u ? env_brdf_approx(f0, roughness, nov) : env_brdf_approx2(f0, roughness * roughness, nov);
    }
    return specular;
}

// Bits 4..5 give the selected lobe (2 clearcoat, 3 wet). Low bits
// are zero on skipped tiles where the normal texture was never written.
// Leave dry base and subsurface guides exactly as the G-buffer gave them.
float4 finish_at(int2 p)
{
    uint material_flags = material_in.Load(int3(p, 0));
    float4 result = 0.0;
    [branch] if ((material_flags & 7u) != 0u && (material_flags & 32u) != 0u)
    {
        float4 packed_nr = finish_in.Load(int3(p, 0));
        if (any(packed_nr))
            result = float4(oct24(packed_nr.xyz), packed_nr.w);
    }
    return result;
}

// Opaque RR guides only. Adapted from the plane-aware Toksvig filter in
// larp-huang 0.60.5 (dlssrr.rs). Use the current jittered camera and the
// full render grid regardless of the resolution of the reflection trace.
// The first eight AROUND offsets are the four axial and four diagonal taps.
void toksvig_guides(int2 p, float rz, bool finished, inout float3 n, inout float roughness)
{
    float z = view_distance(rz);
    float3 ray = eye_ray((float2)p + 0.5);
    float3 centre = z * ray;
    float tolerance = max(0.025, 0.015 * z);
    // Accumulate normal differences from the centre, whose weight is two.
    float3 delta_n = 0.0;
    float total = 2.0;
    [unroll] for (uint i = 0u; i < 8u; ++i)
    {
        int2 q = p + AROUND[i];
        if (any(q < 0) || any(q >= (int2)size))
            continue;
        float depth = rz_of(depth_in.Load(int3(q, 0)));
        if (!(depth > 0.0) || asuint(depth) > asuint(1.0))
            continue;
        // Compare distance from the surface plane, not Z alone. At grazing
        // angles adjacent road pixels can be far apart along the view.
        float3 other = view_distance(depth) * eye_ray((float2)q + 0.5);
        float plane_weight = saturate(1.0 - abs(dot(n, other - centre)) / tolerance);
        float3 normal = n;
        float other_r = roughness;
        [branch] if (finished)
        {
            // Never mix a wet/coat centre with dry or unwritten taps.
            float4 tap = finish_at(q);
            if (!any(tap))
                continue;
            normal = tap.xyz;
            other_r = tap.w;
        }
        else
        {
            float4 nr = normals_in.Load(int3(q, 0));
            normal = oct24(nr.yzw);
            other_r = saturate(1.0 - nr.x);
        }
        float dr = other_r - roughness;
        float facing = saturate((dot(n, normal) - 0.72) / 0.28);
        // Reject sharp changes in finish, even when two materials lie flat.
        float material = saturate((0.25 - abs(dr)) / 0.18);
        float weight = plane_weight * facing * material * (i < 4u ? 1.0 : 0.70710678);
        delta_n += weight * (normal - n);
        total += weight;
    }
    float3 mean_n = n + delta_n / total;
    float len = length(mean_n);
    float3 axis = mean_n / max(len, 1e-4);
    float variance = saturate((1.0 - len) / max(len, 0.25));
    // Neighbour roughness only gates the normal taps. Broaden the centre
    // roughness using the variance of the accepted normals.
    float broadened = sqrt(saturate(roughness * roughness + 0.15 * max(variance - 0.01, 0.0)));
    float grazing = saturate((0.85 - abs(dot(axis, normalize(ray)))) / 0.55);
    float amount = toksvig * saturate((0.65 - roughness) / 0.20)
                 * max(0.96 * grazing, 0.85 * saturate(14.0 * variance));
    // Never make a rough pixel glossier. Keep an unchanged normal exact.
    if (amount > 0.0 && any(delta_n != 0.0))
        n = normalize(lerp(n, axis, amount));
    roughness = lerp(roughness, max(roughness, broadened), amount);
}

void guide(int2 p, bool copy_found, uint captured_sequence)
{
    uint seed = flags >> 16;
    bool sample_here = false;
    [branch] if (seed != 0u)
    {
        uint slot = (seed - 1u + 37u * ((uint)p.x >> 4) + 71u * ((uint)p.y >> 4)) & 255u;
        sample_here = all(((uint2)p & 15u) == uint2(slot & 15u, slot >> 4));
        if (sample_here)
        {
            count_probe(0u);
#ifdef RR_PROBE
            count_probe((flags & HIT) == 0u ? 2u : (copy_found ? 3u : 4u));
#endif
        }
    }
    int3 p3 = int3(p, 0);
    float4 rt0 = albedo_in.Load(p3);
    float4 rt1 = normals_in.Load(p3);
    float4 rt2 = specular_in.Load(p3);
    bool with_depth = (flags & DEPTH) != 0u;
    bool with_camera = with_depth && (flags & CAMERA) != 0u;
    bool with_hit = (flags & HIT) != 0u;
    float rz = 1.0;
    bool sky;
    if (with_depth)
    {
        rz = rz_of(depth_in.Load(p3));
        sky = rz <= 0.0;
    }
    else
        // Without depth: a texel the pass left clear.
        sky = !any(rt0.rgb) && !any(rt1) && !any(rt2.rgb);
    // Water or glass in front of the G-buffer's surface or the sky: the
    // pixel's surface is the layer's.
    Layer layer;
    layer.on = false;
    layer.glass = false;
    layer.rz = rz;
    layer.normal = float3(0.0, 0.0, 1.0);
    layer.roughness = 1.0;
    layer.f0 = 0.04;
    [branch] if (with_depth && (layers & (LAYER_WATER | LAYER_GLASS)) != 0u)
        layer = layer_at(p, rz);
    bool open_sky = sky;
    sky = sky && !layer.on;
    if (sky)
    {
#ifdef RR_PROBE
        if (sample_here)
            count_probe(1u);
#endif
        albedo_out[p] = float4(0.5, 0.5, 0.5, 1.0);
        specular_out[p] = float4(0.0, 0.0, 0.0, 1.0);
        normals_out[p] = float4(0.0, 0.0, 0.0, 0.0);
        if (with_hit)
            hit_out[p] = FAR;
        if ((flags & RESPONSIVITY) != 0u)
            responsivity_out[p] = 0.0;
        // Nothing reflects there: the sky's own motion.
        if ((flags & SPECULAR_MV) != 0u)
            specular_mv_out[p] = motion_for_rr(motion(p), 0.0);
        history_out[p] = float4(0.0, with_depth ? 0.0 : -1.0, 0.0, 0.0);
        return;
    }
    float3 albedo = (flags & ALBEDO_DECODE) != 0u ? srgb_to_linear(saturate(rt0.rgb)) : rt0.rgb;
    float3 n = oct24(rt1.yzw);
    float roughness = saturate(1.0 - rt1.x);
    // Stored as sqrt(1 - sqrt(1 - F0)).
    float3 s = saturate(rt2.rgb);
    float3 a = 1.0 - s * s;
    float3 f0 = 1.0 - a * a;
    bool pane = layer.glass && layer.rz != rz;
    if (layer.on)
    {
        rz = layer.rz;
        n = layer.normal;
        roughness = layer.roughness;
        f0 = (float3)layer.f0;
        // Over the sky, the sky's albedo.
        if (open_sky)
            albedo = float3(0.5, 0.5, 0.5);
    }
    // Only the guides supplied to RR are filtered. The history, ray
    // selection, responsivity mask and specular motion use the real surface.
    float3 guide_n = n;
    float guide_r = roughness;
    bool opaque_depth = with_depth && !layer.on && rz > 0.0 && asuint(rz) <= asuint(1.0);
    bool paired = false;
    [branch] if (opaque_depth && finish_ticket != 0u)
        paired = finish_marker.Load(0) == finish_ticket;
    float4 finish = 0.0;
    [branch] if (paired)
        finish = finish_at(p);
    bool finished = any(finish);
    if (finished)
    {
        guide_n = finish.xyz;
        guide_r = finish.w;
    }
    [branch] if (sample_here && opaque_depth && finish_ticket != 0u)
    {
        count_probe(paired ? 112u : 113u);
        [branch] if (finished)
            count_probe((material_in.Load(p3) & 16u) != 0u ? 114u : 115u);
    }
    [branch] if (toksvig > 0.0 && with_camera && opaque_depth && guide_r < 0.65)
        toksvig_guides(p, rz, finished, guide_n, guide_r);
    float3 specular = specular_albedo(p, f0, guide_n, guide_r);
    // Behind a reflecting pane the room's diffuse albedo darkened, as beer
    // darkens it, so that Ray Reconstruction is less likely to rebuild the
    // room's edges over the reflection.
    if (layer.glass)
    {
        float fresnel = saturate(max(specular.r, max(specular.g, specular.b)));
        albedo *= saturate(1.0 - saturate(fresnel * 2.5 + 0.35 * (1.0 - roughness)));
    }
    albedo_out[p] = float4(albedo, 1.0);
    specular_out[p] = float4(specular, 1.0);
    normals_out[p] = float4(guide_n, guide_r);

    // The pixel's own surface (surface_at), from what is read already.
    Surface c;
    c.ok = true;
    c.distance = -1.0;
    c.position = float3(0.0, 0.0, 0.0);
    c.normal = n;
    if (with_camera)
    {
        c.distance = view_distance(rz);
        c.position = c.distance * eye_ray((float2)p + 0.5);
    }

    // This frame's hit distance, 0 while there is none: the texel's own
    // ray's, else a neighbour's (looked for only then). `fill` is the
    // texel's where the filter took it from the rays around it: the last
    // resort, after the last frame.
    float hit = 0.0;
    float fill = 0.0;
    bool measured = false;
    [branch] if (layer.on)
    {
        // The layer's own rays'.
        [branch] if (with_hit)
        {
            bool own;
            hit = layer_distance(p, layer.glass, n, own);
            measured = own && hit > 0.0;
        }
    }
    else if (copy_found)
    {
        // The texels covering the render size at this shift, as many as
        // the copy holds.
        uint2 dims;
        hit_in.GetDimensions(dims.x, dims.y);
        int2 valid = int2(min((size + (1u << shift) - 1u) >> shift, dims));
        int2 t = min(p >> (int)shift, valid - 1);
        bool own;
        hit = texel(t, valid, own);
        [branch] if ((flags & HIT_MIRROR) != 0u && hit > 0.0)
            hit = mirror_distance(hit, rz);
        if (!own)
        {
            fill = hit;
            hit = 0.0;
        }
        // The title publishes X in bit 0 and Y in bit 1. A sequence
        // disagreement keeps the existing lookup, even on a reservation.
        bool half_rate = shift == 1u && size.x > 1u;
        bool wants_phase = (flags & PHASE) != 0u && half_rate;
        bool agrees = with_camera && expected_sequence != 0u && captured_sequence == expected_sequence;
        bool phased = wants_phase && agrees;
        uint cycle = captured_sequence - 1u;
        int2 phase_xy = int2(cycle & 1u, (cycle >> 1) & 1u);
#ifdef RR_PROBE
        [branch] if (sample_here)
        {
            // Classify the resolve input before abs(). A value of -1
            // occurs upstream, but this texture has been spatially filtered.
            float raw_hit = hit_in.Load(int3(t, 0)).x;
            count_probe(16u);
            if (raw_hit == -1.0)
                count_probe(17u);
            else if (raw_hit == 1.0)
                count_probe(18u);
            else if (raw_hit < 0.0)
                count_probe(19u);
            if (half_rate)
                count_probe(agrees ? 20u : 21u);
            if (wants_phase)
                count_probe(phased ? 5u : 6u);
        }
        bool observe_owner = sample_here && half_rate && agrees;
#else
        bool observe_owner = false;
#endif
        [branch] if ((phased || observe_owner) && hit > 0.0)
        {
            bool accepted = accepts_sample(p, t, c, phase_xy);
#ifdef RR_PROBE
            if (observe_owner)
            {
                count_probe(22u);
                if (!accepted)
                    count_probe(23u);
            }
#endif
            if (phased && !accepted)
            {
                hit = 0.0;
#ifdef RR_PROBE
                if (sample_here)
                    count_probe(7u);
#endif
            }
        }
        measured = hit > 0.0;
#ifdef RR_PROBE
        // Inside copy_found, before any borrowing, on smooth opaque pixels.
        [branch] if (sample_here && measured && hit < FAR && with_camera && roughness <= 0.25
            && (flags & HIT_MIRROR) != 0u && all(t == p))
            audit_mirror(p, c.position, hit);
#endif
        [branch] if (!measured && with_camera)
            hit = from_neighbour(p, t, valid, c, phased, phase_xy);
    }

    // The last frame where this pixel was, looked up only where it is
    // needed: no hit distance yet, or a pixel the mask may respond at.
    bool reprojects = with_camera && (flags & (VECTORS | HISTORY)) == (VECTORS | HISTORY);
    float reflective = 0.0;
    if (reprojects && (flags & RESPONSIVITY) != 0u)
    {
        specular = specular_albedo(p, f0, n, roughness);
        reflective = reflectivity(roughness, specular);
    }
    bool lost = with_hit && hit == 0.0;
    bool need_past = reprojects && (lost || reflective > 0.0);
    bool write_motion = (flags & SPECULAR_MV) != 0u;
    float2 surface_mv = 0.0;
    [branch] if (write_motion || need_past)
    {
        // The primary vector belongs to the room behind the pane. Use
        // the pane's depth instead. previous_pixel includes the previous
        // jitter, so remove only the delta added at history lookup.
        [branch] if (pane)
        {
            bool known = false;
            [branch] if (with_camera && (flags & (PREV_DEPTH | SPECULAR_MV)) != 0u)
            {
                float2 at;
                known = previous_pixel(c.position, at);
                float2 v = at - ((float2)p + 0.5) - history_delta;
                known = known && all((asuint(v) & 0x7fffffffu) < 0x7f800000u);
                if (known)
                    surface_mv = v;
            }
            need_past = need_past && known;
        }
        else
            surface_mv = motion(p);
    }
    Past past = no_past();
    [branch] if (need_past)
        past = past_at((float2)p + 0.5 + surface_mv + history_delta, c);
#ifdef RR_PROBE
    [branch] if (sample_here && reprojects && !pane)
        vote_jitter((float2)p + 0.5 + motion(p), c);
#endif

    bool carried = false;
    bool filled = false;
    if (with_hit)
    {
        if (hit == 0.0 && past.hit > 0.0)
        {
            hit = past.hit;
            carried = true;
        }
        if (hit == 0.0 && fill > 0.0)
        {
            hit = fill;
            filled = true;
        }
        hit_out[p] = hit > 0.0 ? hit : FAR;
    }
#ifdef RR_PROBE
    if (sample_here && with_hit)
    {
        uint category = measured ? (hit < FAR ? 8u : 9u) :
                        (carried ? 11u : (filled ? 24u : (hit > 0.0 ? 10u : 12u)));
        count_probe(category);
    }
#endif
    // Only a ray's own value of this frame is kept as one; any other below 0
    // (never taken again), and none as none.
    history_out[p] = float4(measured ? hit : -hit, with_camera ? c.distance : -1.0, oct_encode(n));

    if ((flags & RESPONSIVITY) != 0u)
        responsivity_out[p] = responsiveness(past, reflective, roughness, hit, measured);

    // Keep zero distinct from a measured miss for the motion solver even
    // though the distance output represents both as FAR.
    [branch] if (write_motion)
    {
        Found found;
        float2 mv = specular_motion(p, c, layer.on, pane, surface_mv, roughness, hit, measured, found);
        specular_mv_out[p] = motion_for_rr(mv, surface_mv);
#ifdef RR_PROBE
        if (sample_here)
        {
            count_probe(25u + found.how);
            if (found.moving)
                count_probe(29u);
            if (found.how != 0u)
            {
                // The title's motion vector at the surface beyond the
                // camera's: within half a pixel, one, two, or more.
                float shown = length(found.shown);
                count_probe(shown <= 0.5 ? 30u : (shown <= 1.0 ? 31u : (shown <= 2.0 ? 32u : 33u)));
                if (found.deep)
                    count_probe(34u);
                if (found.hidden)
                    count_probe(found.cover_moving ? 36u : 35u);
                count_probe(found.solved ? 37u : 38u);
                if (found.instance)
                    count_probe(39u);
            }
        }
#endif
    }
}

[numthreads(16, 16, 1)]
void main(uint3 id : SV_DispatchThreadID)
{
    // The dispatch covers the render size rounded up to whole groups.
    if (any(id.xy >= size))
        return;
    // Whether this dispatch's copy was written before it: the card's
    // answer (crate::rr::hit). The marker is read only with a copy bound.
    bool copy_found = false;
    uint captured_sequence = 0u;
    if ((flags & HIT) != 0u)
    {
        copy_found = hit_marker.Load(0) == ticket;
        bool read_sequence = (flags & PHASE) != 0u;
#ifdef RR_PROBE
        read_sequence = read_sequence || ((flags >> 16) != 0u && shift == 1u);
#endif
        if (copy_found && read_sequence)
            captured_sequence = hit_marker.Load(1);
    }
    guide(int2(id.xy), copy_found, captured_sequence);
}
