# Fidelity's programs written by hand

Compute programs that run in the place of the game's own (`src/render/fidelity/`, `docs/FIDELITY.md`). They are Fidelity's
(`shaders/replace` of its main tree, whose README says how such a program is made and what it may read), unchanged but for two
things. `rt_face.hlsli`: this renderer keeps the corners of the triangles rays hit, not a vector for each. And every `RayQuery` has
`RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES`: this renderer has the boxes among the structures' shapes, which Fidelity's own leaves out, and
no program here knows what to do with one.

- `<hash>.compute.hlsl`: the program. `<hash>`: the sixteen digits of the game's own that it stands in for.
- `<hash>.compute.views`: the structures for rays it traces, where its interface has more than the translation of the game's own.
- `<hash>.compute.interface`: beside one whose own does not translate: what of the interface cannot be read from it.
- `<hash>.compute.dxil`: what Microsoft's compiler (1.8.2505.32) makes of it, which is what the renderer has in it. After a change:

      dxc -T cs_6_6 -E main -O3 -Qstrip_reflect -Qstrip_debug -Fo <hash>.compute.dxil <hash>.compute.hlsl

A new one also wants its line in `src/render/fidelity/list.rs`.
