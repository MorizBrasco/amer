// A list of rectangles (src/render/rectangles.rs): the engine gives three corners of each, and the fourth follows from them.
//
//   dxc -T gs_6_0 -E main                                        -Fo rectangles.dxil      rectangles.hlsl
//   dxc -T gs_6_0 -E main -D COLOUR=float4 -D FIRST=float2       -Fo rectangles_c4_t2.dxil rectangles.hlsl
//   dxc -T gs_6_0 -E main -D FIRST=float2                        -Fo rectangles_t2.dxil    rectangles.hlsl
//   dxc -T gs_6_0 -E main -D FIRST=float4                        -Fo rectangles_t4.dxil    rectangles.hlsl
//   dxc -T gs_6_0 -E main -D FIRST=float4 -D SECOND=float4       -Fo rectangles_t4_t4.dxil rectangles.hlsl
//
// One of the three lies between the other two: it has its x from one of them and its y from the other. Which one that is varies (the pictures over
// the whole screen come as top left, bottom left, bottom right, the tiles of the lighting as top left, bottom left, top right). The fourth lies
// opposite it, and so do its values: a + b - between. That is right for three corners at one distance; others, and three that are no such corners,
// stay the triangle they are.
struct Corner {
    float4 at : SV_Position;
#ifdef COLOUR
    COLOUR colour : COLOR0;
#endif
#ifdef FIRST
    FIRST first : TEXCOORD0;
#endif
#ifdef SECOND
    SECOND second : TEXCOORD1;
#endif
};

Corner opposite(Corner a, Corner b, Corner between) {
    Corner c;
    c.at = a.at + b.at - between.at;
#ifdef COLOUR
    c.colour = a.colour + b.colour - between.colour;
#endif
#ifdef FIRST
    c.first = a.first + b.first - between.first;
#endif
#ifdef SECOND
    c.second = a.second + b.second - between.second;
#endif
    return c;
}

bool lies_between(float2 it, float2 a, float2 b) {
    return (it.x == a.x && it.y == b.y) || (it.x == b.x && it.y == a.y);
}

[maxvertexcount(4)]
void main(triangle Corner c[3], inout TriangleStream<Corner> drawn) {
    const float2 p0 = c[0].at.xy, p1 = c[1].at.xy, p2 = c[2].at.xy;
    const float w = c[0].at.w;
    const bool level = w > 0 && c[1].at.w == w && c[2].at.w == w;
    const bool apart = any(p0 != p1) && any(p0 != p2) && any(p1 != p2);
    // Both halves share the line through the first corner, and face as the triangle does.
    Corner strip[4] = { c[0], c[1], c[2], c[2] };
    uint corners = 3;
    if (level && apart) {
        if (lies_between(p0, p1, p2)) {
            strip[0] = c[1]; strip[1] = opposite(c[1], c[2], c[0]); strip[2] = c[0]; strip[3] = c[2]; corners = 4;
        } else if (lies_between(p1, p2, p0)) {
            strip[0] = c[1]; strip[1] = c[2]; strip[2] = c[0]; strip[3] = opposite(c[2], c[0], c[1]); corners = 4;
        } else if (lies_between(p2, p0, p1)) {
            strip[0] = c[2]; strip[1] = c[0]; strip[2] = c[1]; strip[3] = opposite(c[0], c[1], c[2]); corners = 4;
        }
    }
    drawn.Append(strip[0]);
    drawn.Append(strip[1]);
    drawn.Append(strip[2]);
    if (corners == 4) {
        drawn.Append(strip[3]);
    }
}
