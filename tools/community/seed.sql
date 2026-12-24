-- The first configs: the sets from PR #390 and the maintainer's test setup. Controller and mouse switches are
-- left out: the launcher keeps each player's own. Apply once after schema.sql.
INSERT OR IGNORE INTO configs (id, name, author, note, chip, family, ram_gb, macos, fps, switches, owner, ip, created_at, verified) VALUES
('c_m5prorays1', '1080p Balanced, FSR 4 Lite, hardware rays', 'sahib453 (maintainer)',
 'The maintainer''s test setup: 1920 × 1080 output, Balanced render scale (58%), FSR 4 Lite upscaling and hardware rays. Measured with frame generation off, then on.',
 'M5 Pro', 10, 24, '27.2', NULL,
 '{"RAYS":"1","WINMAC_FIDELITYFX_METALFX":"temporal","WINMAC_FSR4":"412","WINMAC_FSR4_MODE":"lite","WINMAC_OUTPUT":"1920x1080","WINMAC_UPSCALER_MODE":"balanced"}',
 'seed', 'seed', unixepoch(), 1),
('c_m1max32bal', 'Balanced 1080p, no rays', 'Community (PR #390)',
 'Measured on an M1 Max with 32 GB. Fill lighting (RAYS=0), FSR 4 Lite temporal upscaling at 1920 × 1080, frame generation off.',
 'M1 Max', 7, 32, NULL, NULL,
 '{"RAYS":"0","WINMAC_APU_ASYNC":"1","WINMAC_AUDIO_CUSHION_MS":"20","WINMAC_AUDIO_DIAG":"0","WINMAC_AUDIO_PRIORITY":"1","WINMAC_AUDIO_STEADY":"1","WINMAC_CROWD_DENSITY":"0.2","WINMAC_DEPTH_OF_FIELD":"0","WINMAC_DRAW_SCALE":"0.5","WINMAC_DSP_ASYNC":"1","WINMAC_DSTORAGE_MEMCACHE":"1","WINMAC_DSTORAGE_MEMCACHE_CHECK":"1","WINMAC_DSTORAGE_MEMCACHE_MB":"256","WINMAC_DSTORAGE_MEMCACHE_ZLIB":"1","WINMAC_DSTORAGE_MEMCACHE_ZLIB_MB":"128","WINMAC_DSTORAGE_ZLIB":"1","WINMAC_FIDELITYFX_METALFX":"temporal","WINMAC_FSR4":"412","WINMAC_FSR4_MODE":"lite","WINMAC_GPU":"metal","WINMAC_LOW_LATENCY":"on","WINMAC_METALFX_FG_CLEAN":"0","WINMAC_METALFX_FG_SPACING":"2","WINMAC_METALFX_SHARPNESS":"0","WINMAC_METAL_F16_RNE":"1","WINMAC_METAL_FPS_OVERLAY":"1","WINMAC_METAL_INIT_PROBE_RAYS":"0","WINMAC_METAL_NO_APP_NAP":"1","WINMAC_METAL_SINGLE_CLAMP":"1","WINMAC_METAL_TEX_MIP_DROP":"1","WINMAC_NO_HANG_WATCHDOG":"1","WINMAC_OUTPUT":"1920x1080","WINMAC_PREWARM_PIPELINES":"0","WINMAC_SHADOW_26":"1","WINMAC_SPATIAL_QUEUE":"0","WINMAC_TRAFFIC_DENSITY":"0.2","WINMAC_UPSCALER_MODE":"55%","WINMAC_WAIT_FOR_CULL":"0"}',
 'seed', 'seed', unixepoch() - 1, 0),
('c_16gb1080bl', '1080p Balanced', 'Community (PR #390)',
 '16 GB base set. Keeps the shader cache, FG_PROJECT=1 and the QOL defaults: 1080p output with balanced upscaling and FSR 4 off.',
 NULL, NULL, 16, NULL, NULL,
 '{"RAYS":"0","WINMAC_AUDIO_CUSHION_MS":"20","WINMAC_CROWD_DENSITY":"0.2","WINMAC_DEPTH_OF_FIELD":"0","WINMAC_DRAW_SCALE":"0.5","WINMAC_DSTORAGE_BATCH":"1","WINMAC_FSR4":"0","WINMAC_METALFX_SHARPNESS":"0","WINMAC_METAL_F16_RNE":"1","WINMAC_METAL_GOVERNOR":"0","WINMAC_METAL_RETINA":"0","WINMAC_METAL_SINGLE_CLAMP":"1","WINMAC_METAL_TEX_MIP_DROP":"1","WINMAC_SET":"16gb","WINMAC_SHADOW_26":"1","WINMAC_TRAFFIC_DENSITY":"0.2","WINMAC_UPSCALER_MODE":"balanced"}',
 'seed', 'seed', unixepoch() - 2, 0),
('c_16gb720fps', '720p Max FPS', 'Community (PR #390)',
 '16 GB base set. 720p output with quality upscaling and frame-generation projection off for the biggest GPU and heat drop on a 10-core fanless Air.',
 NULL, NULL, 16, NULL, NULL,
 '{"RAYS":"0","WINMAC_AUDIO_CUSHION_MS":"20","WINMAC_CROWD_DENSITY":"0.2","WINMAC_DEPTH_OF_FIELD":"0","WINMAC_DRAW_SCALE":"0.5","WINMAC_DSTORAGE_BATCH":"1","WINMAC_FSR4":"0","WINMAC_METALFX_FG_PROJECT":"0","WINMAC_METALFX_SHARPNESS":"0","WINMAC_METAL_F16_RNE":"1","WINMAC_METAL_GOVERNOR":"0","WINMAC_METAL_RETINA":"0","WINMAC_METAL_SINGLE_CLAMP":"1","WINMAC_METAL_TEX_MIP_DROP":"1","WINMAC_OUTPUT":"1280x720","WINMAC_SET":"16gb","WINMAC_SHADOW_26":"1","WINMAC_TRAFFIC_DENSITY":"0.2","WINMAC_UPSCALER_MODE":"quality"}',
 'seed', 'seed', unixepoch() - 3, 0);
