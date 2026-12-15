# ADR-0008 — A shared video frame stays owned by the decoder

- Status: accepted (M2)
- Date: 2026-12-15
- Requirements: FR-2.2, NFR-3

## Context

On Windows with `video-ffmpeg`, hardware frames are zero-copy: the decoder hands
the renderer a raw `ID3D12Resource` pointer (or an OS shared handle) for the
texture FFmpeg just decoded into, and the renderer samples that texture directly
on the GPU. No pixels cross the CPU.

The first implementation returned only the pointer. The `AVFrame` was dropped as
soon as `next_shared_frame` returned, which released its buffer back to FFmpeg's
frame pool. The decoder then reused that pool slot for a later picture and wrote
into the texture the renderer was still displaying. The visible result was
motion that stuttered and glitched even though `frame_drops` stayed at 0: the
daemon was presenting on time, but some presented textures were being
overwritten by the decoder.

The bug was invisible to the frame-drop counter and to CPU/RSS metrics, and it
got worse as the pool shrank.

## Decision

Keep a small FIFO of the most recently decoded hardware frames inside the
decoder (`HELD_SHARED_FRAMES = 2`) and push every shared frame into it. Dropping
an `AVFrame` from the FIFO is what returns the pool slot to the decoder.

Two slots are enough because the decode worker never runs more than
`FRAME_BACKLOG = 1` frame ahead of the render thread: when frame *N+2* is
decoded, the renderer has already presented *N+1* and will present *N+2* next,
so *N* can go back to the pool.

## Consequences

- Motion is smooth; the texture on screen is never written by the decoder.
- The decoder's pool must hold at least two extra surfaces, so the pool cannot
  be trimmed to the bare decode requirement. Measured cost of holding them: 0 MB
  in RSS (the surfaces already exist in the pool).
- Any future path that hands a decoded frame out by reference must follow the
  same rule: the frame object, not just a raw pointer, travels with the frame.
  `DecodedVideoFrame::Cpu` already does this by moving its plane buffers.

## Alternatives rejected

- **Copy the frame before handing it out** — removes the zero-copy benefit and
  costs ~3 MB per frame plus a GPU/CPU copy at 60 Hz.
- **Add a release channel from the render thread to the worker** — more moving
  parts and an extra allocation per frame for the same result; the FIFO bound
  follows directly from the backlog bound.
- **Shrink the hardware frame pool (`extra_hw_frames`)** — tried: it saved ~1 MB
  and made the reuse race more likely. The pool is not where the RSS goes; see
  `docs/benchmarks.md`.
