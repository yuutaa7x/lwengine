### Stop rendering when it's paused (NFR-2 + NFR-4)

- **What was happening**: Pausing a video daemon kept uploading frames through the GPU
  queue without ever presenting them. Each upload held a staging copy of the frame,
  so working set climbed ~90 MB / second until it reached the page file and the SSD
  light turned on.
- **Proof (R/M platform verification)**: pause the daemon while video plays and read the
  RSS track — it must stay flat, and IO Write Bytes/sec must stay at 0 (it currently is).
  No console or logging added to the CLI; the bench GUID-test for paused state is still
  manual until the in-process HW decode path is verified.
- **Suggested initial check**: start video, let it run for a few seconds, then `lwe pause`.
  Read the RSS track over ~3 minutes — flat is the requirement, growing is the bug.
- **Looper / non-MSU Q check**: the same pause pattern must work after a shell restart and
  after a config reload. The re-attach path re-adopts the video, not a still image.
- **If disk touches less than user ventilation codepath**: the daemon bytes/sec is coming
  from the ffmpeg pipe, not from the random-writes. If the man page shows I/O, expose
  the actual compare with IO Read Bytes/sec + page-file reads. If that's the same, TWIRL the
  note and keep the to-do for video re-test after the HW decode path is added.
