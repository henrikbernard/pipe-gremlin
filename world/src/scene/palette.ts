// Every colour in the world. The ground is quiet, so machines, belts and data stand out.
export const COLORS = {
  sky: 0xd9d6c3,
  grass: 0x7c8a5a,
  grassDark: 0x66754a,
  dirt: 0x9a8a63,
  concrete: 0xb3afa0,
  concreteEdge: 0x8d897b,
  steel: 0x9aa29d,
  steelDark: 0x3c4341,
  rubber: 0x2b2f2e,
  cream: 0xe9dfc3,
  bottle: 0x2c5f4c,
  rust: 0xb04e2b,
  mustard: 0xcf9a2f,
  slate: 0x41587d,
  teal: 0x3c8089,
  blueprint: 0x8fb7e8,
  brass: 0xc7973f,
  skin: 0xd9a27c,
  hiVis: 0xf26a2b,
  gremlin: 0x8d54b8,
  gremlinDark: 0x5f3585,
  eye: 0xffd54a,
  /** What the gremlin would change. */
  idea: 0x4fc3ff,
  /** Lines and names on the ground. */
  chalk: 0xf6f1dd,
} as const;

/** The light in the workshop, over a release and over a change that someone tries: the air, the sky above it and the sun. */
export const LIGHT = {
  workshop: { air: COLORS.sky, sky: 0xe6ecf2, sun: 0xffe3b8 },
  release: { air: 0xb4c4d6, sky: 0xc4d8f5, sun: 0xe4e6ff },
  try: { air: 0xe3c3a4, sky: 0xffe2c8, sun: 0xffc488 },
} as const;

/** One colour per raw table. Items keep the colours of the tables they came from. */
export const ORES = [0xe4572e, 0x2f8fd0, 0xf2b632, 0x2fa37c, 0xb560c9, 0xf08bb0, 0x5a6bd8, 0x9ccc3c, 0xd98236, 0x36b9c4, 0xc23b58, 0xeee4c8];

/** Belt chevrons: slow, fast, faster, fastest. */
export const BELTS = [0x7d8078, 0xf0b429, 0xe5533c, 0x3f9be0, 0x46c08a] as const;

export const LAMPS = {
  idle: 0x5d6460,
  working: 0x58b7ff,
  good: 0x5fdc7c,
  unchecked: 0xffc53d,
  warning: 0xffc53d,
  bad: 0xff4b38,
  blocked: 0xc9793a,
  changed: 0xffc53d,
  tainted: 0xb45cff,
} as const;

/** Data that the gremlin has had its hands on. */
export const TAINTED = [0xb45cff, 0x8a3ad6, 0xd59bff];
