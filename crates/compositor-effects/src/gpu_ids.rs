//! Effect ids the GPU compositor (`effectcraft-gpu`) implements, one group per kernel module
//! (`fx_color` uses [`COLOR`], and so on; [`DIRECT`] are dispatched in `effects.rs` itself).
//! The registry's GPU badges come from these groups ([`crate::is_gpu_effect`]).

/// Dispatched directly in `effects.rs`.
pub const DIRECT: &[&str] = &[
    "ec.blur.gaussian",
    "ec.blur.fastbox",
    "ec.blur.directional",
    "ec.stylize.glow",
    "ec.perspective.dropshadow",
    "ec.distort.transform",
    "ec.color.curves",
    "ec.color.huesaturation",
    "ec.color.levels",
    "ec.channel.invert",
    "ec.noise.fractal",
    "ec.color.tint",
    "ec.color.brightnesscontrast",
    "ec.color.exposure",
    "ec.generate.fill",
    "ec.generate.gradientramp",
];

/// Implemented in `fx_color`.
pub const COLOR: &[&str] = &[
    "ec.color.colorbalance",
    "ec.color.vibrance",
    "ec.color.lumetri",
    "ec.color.blackwhite",
    "ec.color.tritone",
    "ec.color.colorama",
    "ec.color.channelmixer",
    "ec.color.selectivecolor",
    "ec.key.linearcolor",
    "ec.keying.keylight",
];

/// Implemented in `fx_distort`.
pub const DISTORT: &[&str] = &[
    "ec.distort.turbulentdisplace",
    "ec.distort.displacementmap",
    "ec.distort.wavewarp",
    "ec.distort.ripple",
    "ec.distort.twirl",
    "ec.distort.bulge",
    "ec.distort.cclens",
    "ec.distort.meshwarp",
    "ec.stylize.mosaic",
    "ec.stylize.findedges",
    "ec.stylize.emboss",
];

/// Implemented in `fx_generate`.
pub const GENERATE: &[&str] = &[
    "ec.blur.radial",
    "ec.blur.cameralens",
    "ec.blur.ccradialfast",
    "ec.transition.venetian",
    "ec.transition.linearwipe",
    "ec.transition.radialwipe",
    "ec.transition.gradientwipe",
    "ec.generate.cellpattern",
    "ec.generate.checkerboard",
    "ec.generate.grid",
    "ec.generate.fourcolor",
    "ec.noise.noise",
    "ec.noise.addgrain",
];

/// Implemented in `fx_key`.
pub const KEY: &[&str] = &[
    "ec.key.colorkey",
    "ec.key.luma",
    "ec.key.colorrange",
    "ec.key.extract",
    "ec.key.differencematte",
    "ec.key.colordifference",
    "ec.key.screen",
    "ec.key.spill",
    "ec.key.advancedspill",
    "ec.key.keycleaner",
    "ec.key.unmult",
    "ec.matte.simplechoker",
    "ec.matte.mattechoker",
    "ec.matte.refinesoft",
    "ec.matte.refinehard",
    "ec.channel.setmatte",
    "ec.channel.setchannels",
    "ec.channel.shiftchannels",
    "ec.channel.removecolormatting",
    "ec.channel.arithmetic",
    "ec.channel.solidcomposite",
    "ec.channel.combiner",
    "ec.channel.blend",
    "ec.channel.calculations",
    "ec.channel.compoundarithmetic",
];

/// Implemented in `fx_stylize`.
pub const STYLIZE: &[&str] = &[
    "ec.stylize.posterize",
    "ec.stylize.threshold",
    "ec.stylize.ccthreshold",
    "ec.stylize.ccthresholdrgb",
    "ec.stylize.strobe",
    "ec.stylize.ccvignette",
    "ec.stylize.scatter",
    "ec.stylize.brushstrokes",
    "ec.stylize.roughenedges",
    "ec.stylize.texturize",
    "ec.stylize.motiontile",
    "ec.stylize.cckaleida",
    "ec.stylize.ccrepetile",
    "ec.distort.mirror",
    "ec.distort.offset",
    "ec.distort.polar",
    "ec.distort.spherize",
    "ec.distort.cornerpin",
    "ec.distort.opticscompensation",
    "ec.distort.magnify",
    "ec.distort.ccslant",
    "ec.distort.ccsmear",
    "ec.distort.ccsplit",
    "ec.distort.ccsplit2",
    "ec.distort.cctiler",
    "ec.distort.ccgriddler",
    "ec.distort.liquify",
    "ec.distort.twirllegacy",
    "ec.distort.ccripplepulse",
    "ec.distort.ccpowerpin",
    "ec.distort.ccflomotion",
];

/// Implemented in `fx_noise` (Fractal Noise's other modes come through `fx_noise::fractal_extra`).
pub const NOISE: &[&str] = &[
    "ec.noise.turbulent",
    "ec.noise.median",
    "ec.noise.medianlegacy",
    "ec.noise.dustscratches",
    "ec.noise.removegrain",
    "ec.noise.noisealpha",
    "ec.noise.noisehls",
    "ec.noise.noisehlsauto",
    "ec.blur.smart",
    "ec.blur.bilateral",
    "ec.blur.sharpen",
    "ec.blur.unsharp",
    "ec.blur.compound",
    "ec.blur.channel",
    "ec.channel.minimax",
    "ec.time.echo",
    "ec.time.posterizetime",
];

/// Implemented in `fx_tone`.
pub const TONE: &[&str] = &[
    "ec.color.levelsic",
    "ec.color.gammapedestalgain",
    "ec.color.photofilter",
    "ec.color.changecolor",
    "ec.color.changetocolor",
    "ec.color.leavecolor",
    "ec.color.broadcast",
    "ec.color.colorbalancehls",
    "ec.color.videolimiter",
    "ec.color.psarbitrarymap",
    "ec.color.cctoner",
    "ec.color.cccoloroffset",
    "ec.color.cckernel",
    "ec.color.autolevels",
    "ec.color.autocontrast",
    "ec.color.autocolor",
    "ec.color.equalize",
    "ec.color.shadowhighlight",
    "ec.color.cccolorneutralizer",
    "ec.color.colorstabilizer",
];

/// Implemented in `fx_warp`.
pub const WARP: &[&str] = &[
    "ec.distort.warp",
    "ec.distort.bezierwarp",
    "ec.distort.ccbendit",
    "ec.distort.ccpageturn",
    "ec.distort.smear",
    "ec.distort.reshape",
    "ec.stylize.coloremboss",
    "ec.stylize.cartoon",
];

/// Implemented in `fx_extra`.
pub const EXTRA: &[&str] = &[
    "ec.generate.circle",
    "ec.generate.ellipse",
    "ec.transition.iriswipe",
    "ec.perspective.bevelalpha",
    "ec.perspective.beveledges",
    "ec.obsolete.gaussianlegacy",
];

/// Implemented in `fx_depth`.
pub const DEPTH: &[&str] = &[
    "ec.3d.channelextract",
    "ec.3d.cryptomatte",
    "ec.3d.depthmatte",
    "ec.3d.depthoffield",
    "ec.3d.extractor",
    "ec.3d.fog3d",
    "ec.3d.idmatte",
    "ec.3d.identifier",
];

/// Implemented in `fx_lut`.
pub const LUT: &[&str] = &[
    "ec.utility.applylut",
    "ec.color.ociocdl",
    "ec.color.ociocolorspace",
    "ec.color.ociodisplay",
    "ec.color.ociofile",
    "ec.color.ociolook",
    "ec.utility.colorprofileconverter",
];

/// Implemented in `fx_sim`.
pub const SIM: &[&str] = &[
    "ec.sim.ccrainfall",
    "ec.sim.ccsnowfall",
    "ec.sim.ccstarburst",
    "ec.sim.ccbubbles",
    "ec.sim.ccdrizzle",
    "ec.sim.cchair",
    "ec.sim.ccmrmercury",
    "ec.sim.caustics",
    "ec.sim.waveworld",
    "ec.sim.foam",
    "ec.sim.shatter",
    "ec.sim.carddance",
    "ec.transition.cardwipe",
];

/// Implemented in `fx_particles`.
pub const PARTICLES: &[&str] = &[
    "ec.sim.ccparticleworld",
    "ec.sim.ccparticlesystems2",
    "ec.sim.particleplayground",
    "ec.sim.ccballaction",
    "ec.sim.ccpixelpolly",
    "ec.sim.ccscatterize",
    "ec.noise.curlnoise",
];

/// Implemented in `fx_vr`.
pub const VR: &[&str] = &[
    "ec.vr.blur",
    "ec.vr.chromaticaberrations",
    "ec.vr.colorgradients",
    "ec.vr.converter",
    "ec.vr.denoise",
    "ec.vr.digitalglitch",
    "ec.vr.fractalnoise",
    "ec.vr.glow",
    "ec.vr.planetosphere",
    "ec.vr.rotatesphere",
    "ec.vr.sharpen",
    "ec.vr.spheretoplane",
];

/// Implemented in `fx_light`.
pub const LIGHT: &[&str] = &["ec.generate.cclightrays", "ec.generate.cclightburst", "ec.generate.cclightsweep", "ec.transition.cclightwipe"];

/// Implemented in `fx_transition`.
pub const TRANSITION: &[&str] = &[
    "ec.transition.blockdissolve",
    "ec.transition.ccglasswipe",
    "ec.transition.ccgridwipe",
    "ec.transition.ccimagewipe",
    "ec.transition.ccjaws",
    "ec.transition.cclinesweep",
    "ec.transition.ccradialscalewipe",
    "ec.transition.ccscalewipe",
    "ec.transition.cctwister",
    "ec.transition.ccwarpomatic",
    "ec.perspective.radialshadow",
    "ec.distort.ccbender",
    "ec.distort.ccblobbylize",
    "ec.perspective.cccylinder",
    "ec.perspective.ccsphere",
    "ec.perspective.ccspotlight",
    "ec.perspective.ccenvironment",
    "ec.perspective.3dglasses",
];

/// Implemented in `fx_text`.
pub const TEXT: &[&str] = &["ec.text.numbers", "ec.text.timecode"];

/// Implemented in `fx_time`.
pub const TIME: &[&str] =
    &["ec.time.timedifference", "ec.time.timedisplacement", "ec.time.ccforcemotionblur", "ec.time.ccwidetime", "ec.time.pixelmotionblur", "ec.time.timewarp"];

/// Implemented in `fx_pixel2`.
pub const PIXEL2: &[&str] = &[
    "ec.blur.cccross",
    "ec.blur.ccradial",
    "ec.blur.ccvector",
    "ec.blur.reduceflicker",
    "ec.channel.cccomposite",
    "ec.color.colorlink",
    "ec.utility.cineon",
    "ec.utility.hdrcompander",
    "ec.utility.hdrcompression",
    "ec.utility.growbounds",
    "ec.utility.ccoverbrights",
    "ec.stylize.ccblockload",
    "ec.stylize.ccburnfilm",
    "ec.stylize.ccglass",
    "ec.stylize.cchextile",
    "ec.stylize.ccmrsmoothie",
    "ec.stylize.ccplastic",
    "ec.key.innerouter",
    "ec.key.ccsimplewireremoval",
    "ec.obsolete.basic3d",
];

/// Implemented in `fx_gen2`.
pub const GEN2: &[&str] = &[
    "ec.obsolete.lightning",
    "ec.generate.advancedlightning",
    "ec.generate.beam",
    "ec.generate.lensflare",
    "ec.generate.radiowaves",
    "ec.generate.vegas",
    "ec.generate.stroke",
    "ec.generate.scribble",
    "ec.generate.writeon",
    "ec.generate.paintbucket",
    "ec.generate.eyedropperfill",
    "ec.generate.ccgluegun",
    "ec.generate.ccthreads",
    "ec.generate.audiospectrum",
    "ec.generate.audiowaveform",
    "ec.obsolete.basictext",
    "ec.obsolete.pathtext",
];

/// Every group above.
pub const GROUPS: &[&[&str]] =
    &[DIRECT, COLOR, DISTORT, GENERATE, KEY, STYLIZE, NOISE, TONE, WARP, EXTRA, DEPTH, LUT, SIM, PARTICLES, VR, LIGHT, TRANSITION, TEXT, TIME, PIXEL2, GEN2];
