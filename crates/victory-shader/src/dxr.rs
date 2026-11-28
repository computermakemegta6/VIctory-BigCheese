//! The DXR 1.1 port, piece 1: the triangles of one of the title's own
//! bottom-level structures, as a host acceleration structure takes them.
//!
//! The title builds its structures in the console GPU's node format
//! ([`crate::bvh`]) and walks them in its own programs, one node test at a
//! time (`docs/fork-ray-tracing.md`). DXR 1.1 (`RayQuery`) walks a
//! structure the host's driver builds from triangles, so the port needs
//! the triangles behind each of the title's structures. The title never
//! describes them to the host; they are in the structure itself: every
//! triangle a ray can hit sits in a triangle node, with its three vertices.
//!
//! [`flatten`] walks a structure from its root as a ray could, every box
//! the node test can enter, and lists each triangle it reaches once, its
//! vertices in the order [`bvh::triangle_vertices`] gives (so the host's
//! barycentrics are the title's I and J, and its front face, clockwise, is
//! the title's), with the node pointer that named it. A host hit's
//! primitive index is then a place in that list, and the pointer is what
//! the title's own walk would have reached.
//!
//! This is the reference: the card's version of the walk (a compute pass
//! after the title's builder and its unpacking of the static structures)
//! must give the same list, and its tests compare against this one, as the
//! node test's do against [`crate::bvh`].
//!
//! The title's dynamic structures are not always whole (some overlap each
//! other; `docs/fork-ray-tracing.md`, known gaps), so the walk is bounded:
//! nodes outside the structure, nodes met twice and kinds a bottom level
//! does not have are counted and left out, and it stops at a number of
//! nodes.

use crate::bvh;
use std::collections::HashSet;

/// One triangle of a structure.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Triangle {
    /// The vertex neither barycentric weighs, then I's, then J's.
    pub vertices: [[f32; 3]; 3],
    /// The title's node pointer that names it: the triangle node's offset
    /// in 8-byte units from the structure's base, and the triangle (0-3)
    /// in the low bits.
    pub pointer: u64,
}

/// What was left out of a walk, by cause.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Left {
    /// Pointers to a node outside the structure.
    pub outside: usize,
    /// Box nodes reached a second time (a structure written over can loop).
    pub again: usize,
    /// Kinds the walk does not take: instance and procedural nodes in a
    /// bottom level, triangle and procedural nodes in a top level.
    pub other: usize,
    /// Nodes that could not be read.
    pub unread: usize,
    /// The walk stopped at its limit with this many pointers not followed.
    pub stopped: usize,
}

impl Left {
    /// Nothing was left out.
    pub fn none(&self) -> bool {
        *self == Self::default()
    }
}

/// A structure's triangles.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Flattened {
    pub triangles: Vec<Triangle>,
    pub left: Left,
}

/// Where a structure lies, for [`flatten`].
#[derive(Debug, Clone, Copy)]
pub struct Structure {
    /// The byte address node pointers count from.
    pub base: u64,
    /// The bytes from `base` that belong to it (its size in 64-byte nodes
    /// times 64, header dword 1).
    pub size: u64,
    /// The root's node pointer (header dword 12).
    pub root: u64,
}

/// The triangles a ray can reach in `structure`. `read` gives the first 28
/// dwords at a byte address (a 64-byte node's dwords 16-27 are not read);
/// at most `limit` nodes are read.
pub fn flatten(
    structure: Structure,
    read: &mut dyn FnMut(u64) -> Option<[u32; 28]>,
    limit: usize,
) -> Flattened {
    let mut triangles = Vec::new();
    let left = walk(structure, read, limit, false, &mut |pointer, words| {
        triangles.push(Triangle {
            vertices: bvh::triangle_vertices(words, bvh::kind(pointer)),
            pointer,
        });
    });
    Flattened { triangles, left }
}

/// A top level's instances a ray can reach.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Instances {
    /// Their node pointers (kind 6), each once, in the order a walk that
    /// takes children in order meets them.
    pub pointers: Vec<u64>,
    pub left: Left,
}

/// The instances a ray can reach in top level `structure`, as [`flatten`]
/// lists a bottom level's triangles. An instance node (128 bytes) is not
/// read and not counted against `limit`; triangle and procedural nodes
/// count as [`Left::other`].
pub fn instances(
    structure: Structure,
    read: &mut dyn FnMut(u64) -> Option<[u32; 28]>,
    limit: usize,
) -> Instances {
    let mut pointers = Vec::new();
    let left = walk(structure, read, limit, true, &mut |pointer, _| {
        pointers.push(pointer)
    });
    Instances { pointers, left }
}

/// The walk under [`flatten`] (`top` false: the leaves are triangles) and
/// [`instances`] (`top`: the leaves are instances, not read).
fn walk(
    structure: Structure,
    read: &mut dyn FnMut(u64) -> Option<[u32; 28]>,
    limit: usize,
    top: bool,
    leaf: &mut dyn FnMut(u64, &[u32; 28]),
) -> Left {
    let mut left = Left::default();
    let mut boxes_seen: HashSet<u64> = HashSet::new();
    let mut leaves_seen: HashSet<u64> = HashSet::new();
    let mut stack = vec![structure.root];
    let mut read_nodes = 0usize;
    while let Some(pointer) = stack.pop() {
        let offset = (pointer >> 3) << 6;
        let kind = bvh::kind(pointer);
        let is_leaf = if top { kind == 6 } else { kind <= 3 };
        let bytes = if kind == 5 || (top && kind == 6) {
            128
        } else {
            64
        };
        if offset
            .checked_add(bytes)
            .is_none_or(|end| end > structure.size)
        {
            left.outside += 1;
            continue;
        }
        let address = structure.base.wrapping_add(offset);
        if is_leaf {
            if !leaves_seen.insert(pointer) {
                // Two boxes that name one triangle (or instance): the host
                // must hold it once, or a ray would hit it twice.
                continue;
            }
            if top {
                leaf(pointer, &[0; 28]);
                continue;
            }
        } else if kind == 4 || kind == 5 {
            if !boxes_seen.insert(address) {
                left.again += 1;
                continue;
            }
        } else {
            left.other += 1;
            continue;
        }
        if read_nodes == limit {
            left.stopped = stack.len() + 1;
            break;
        }
        read_nodes += 1;
        let Some(words) = read(address) else {
            left.unread += 1;
            continue;
        };
        if is_leaf {
            leaf(pointer, &words);
            continue;
        }
        let bounds = if kind == 4 {
            bvh::boxes16(&words)
        } else {
            bvh::boxes32(&words)
        };
        // Last child pushed first, so the list keeps child order.
        for (child, b) in bvh::children(&words).iter().zip(&bounds).rev() {
            // What the node test never returns: no child, or a box switched
            // off (minimum x NaN).
            if *child != bvh::NONE && !b[0].is_nan() {
                stack.push(u64::from(*child));
            }
        }
    }
    left
}

/// One of the title's top-level instances (128 bytes; the node an instance
/// pointer, kind 6, names), as its trace programs read it
/// (`docs/dxr11-port.md`):
///
/// | dwords | holds |
/// |---|---|
/// | 0-11 | a 3x4 matrix, rows of four (taken to be the instance's object-to-world, as the application gave it: check with a dump) |
/// | 12 | instance id (bits 23:0), mask (31:24), as D3D12's instance |
/// | 13 | hit-group contribution (23:0), flags (31:24), as D3D12's |
/// | 14 | the bottom level's root pointer (29:0; all ones: none), bit 30 set for the static world's |
/// | 15 | the bottom level's base address in 256-byte units |
/// | 16-27 | world to object as the trace programs apply it: translation (16-18), then the 3x3 matrix by rows (19-21, 22-24, 25-27) |
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Instance {
    pub object_to_world: [[f32; 4]; 3],
    pub world_to_object: [[f32; 4]; 3],
    pub id_and_mask: u32,
    pub contribution_and_flags: u32,
    /// The bottom level's root pointer; `None` for an instance with none.
    pub root: Option<u32>,
    /// The bottom level's base address (node pointers count from it).
    pub base: u64,
}

/// The root pointer's bits in instance dword 14.
const ROOT_BITS: u32 = 0x3fff_ffff;

impl Instance {
    /// The instance in `words` (its 128 bytes).
    pub fn read(words: &[u32; 32]) -> Self {
        let f = |i: usize| f32::from_bits(words[i]);
        let object_to_world = std::array::from_fn(|r| std::array::from_fn(|c| f(4 * r + c)));
        // Row r: the matrix row at dwords 19 + 3r, the translation at 16 + r.
        let world_to_object =
            std::array::from_fn(|r| [f(19 + 3 * r), f(20 + 3 * r), f(21 + 3 * r), f(16 + r)]);
        let root = words[14] & ROOT_BITS;
        Self {
            object_to_world,
            world_to_object,
            id_and_mask: words[12],
            contribution_and_flags: words[13],
            root: (root != ROOT_BITS).then_some(root),
            base: u64::from(words[15]) << 8,
        }
    }

    /// The mask (bits 31:24 of dword 12); a ray skips the instance when its
    /// own mask has none of these bits.
    pub fn mask(&self) -> u32 {
        self.id_and_mask >> 24
    }

    /// A world-space point in the instance's space, as the trace programs
    /// move a ray's origin: fused multiply-adds onto the translation, x
    /// then y then z for the first row, y then x then z for the others (the
    /// order `CS_LaserLightShadowRaytracing`'s code has).
    pub fn to_object(&self, p: [f32; 3]) -> [f32; 3] {
        std::array::from_fn(|r| {
            let m = &self.world_to_object[r];
            let first = if r == 0 {
                m[0].mul_add(p[0], m[3])
            } else {
                m[1].mul_add(p[1], m[3])
            };
            let second = if r == 0 {
                m[1].mul_add(p[1], first)
            } else {
                m[0].mul_add(p[0], first)
            };
            m[2].mul_add(p[2], second)
        })
    }

    /// How far the two matrices are from being each other's inverse: the
    /// largest difference from the identity of their product. Near 0 when
    /// dwords 0-11 are object to world, as [`Instance`] takes them.
    pub fn inverse_error(&self) -> f32 {
        let (a, b) = (&self.object_to_world, &self.world_to_object);
        let mut worst = 0f32;
        for r in 0..3 {
            for c in 0..4 {
                // (b * a)[r][c], the 4th row of each being (0 0 0 1).
                let mut v = b[r][0] * a[0][c] + b[r][1] * a[1][c] + b[r][2] * a[2][c];
                if c == 3 {
                    v += b[r][3];
                }
                let want = if r == c { 1.0 } else { 0.0 };
                worst = worst.max((v - want).abs());
            }
        }
        worst
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::bvh::tests::{box16, box32, triangles};
    use crate::bvh::{NONE, Ray};
    use std::collections::HashMap;

    const BASE: u64 = 0x40_0000_0000;

    /// A structure in memory: nodes by their offset from `BASE`.
    pub(crate) struct Memory(pub(crate) HashMap<u64, [u32; 28]>);

    impl Memory {
        pub(crate) fn reader(&self) -> impl FnMut(u64) -> Option<[u32; 28]> + '_ {
            |address| self.0.get(&(address - BASE)).copied()
        }
    }

    /// The pointer of the node at `offset` (a multiple of 64) of `kind`.
    pub(crate) fn at(offset: u64, kind: u32) -> u32 {
        (offset >> 6 << 3) as u32 | kind
    }

    /// The bounds of some points, a little wider.
    fn around(points: &[[f32; 3]]) -> [f32; 6] {
        let mut b = [
            f32::INFINITY,
            f32::INFINITY,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NEG_INFINITY,
            f32::NEG_INFINITY,
        ];
        for p in points {
            for a in 0..3 {
                b[a] = b[a].min(p[a] - 0.01);
                b[3 + a] = b[3 + a].max(p[a] + 0.01);
            }
        }
        b
    }

    const OFF: [f32; 6] = [f32::NAN; 6];

    /// A small structure as the title's builder lays one out: a 32-bit root
    /// box with a 16-bit box and a triangle node under it, the 16-bit box
    /// over two triangle nodes, one with a pair of triangles.
    pub(crate) fn world() -> (Memory, Structure) {
        let near = [[0.0, 2.0, 5.0], [2.0, -2.0, 5.0], [-2.0, -2.0, 5.0]];
        let pair = [
            [4.0, 0.0, 8.0],
            [6.0, 0.0, 8.0],
            [4.0, 2.0, 8.0],
            [6.0, 2.0, 8.0],
        ];
        let far = [[-6.0, 0.0, 12.0], [-4.0, 0.0, 12.0], [-5.0, 2.0, 12.0]];
        let mut m = HashMap::new();
        // Offsets: root 0x40 (128 bytes), box16 0xc0, triangle nodes 0x100,
        // 0x140, 0x180.
        m.insert(0x100, triangles(&near, 1 | 2 << 2));
        // Triangle 0 (0, 1, 2) and 1 (1, 3, 2) of the node.
        m.insert(0x140, triangles(&pair, (1 | 2 << 2) | (1 | 2 << 2) << 8));
        m.insert(0x180, triangles(&far, 1 | 2 << 2));
        m.insert(
            0xc0,
            box16(
                [at(0x140, 0), at(0x140, 1), at(0x180, 0), NONE],
                [around(&pair[..3]), around(&pair[1..]), around(&far), OFF],
            ),
        );
        let all: Vec<[f32; 3]> = pair.iter().chain(&far).copied().collect();
        m.insert(
            0x40,
            box32(
                [at(0xc0, 4), at(0x100, 0), NONE, NONE],
                [around(&all), around(&near), OFF, OFF],
            ),
        );
        (
            Memory(m),
            Structure {
                base: BASE,
                size: 0x1c0,
                root: u64::from(at(0x40, 5)),
            },
        )
    }

    /// The nearest hit along `ray` as the title's programs find it: a walk
    /// with a stack, the node test at each node.
    pub(crate) fn walked(memory: &Memory, s: Structure, ray: &Ray) -> Option<(f32, u64)> {
        let mut stack = vec![s.root];
        let mut best: Option<(f32, u64)> = None;
        while let Some(p) = stack.pop() {
            let words = memory.0[&((p >> 3) << 6)];
            let r = bvh::intersect(&words, bvh::kind(p), ray, true);
            if bvh::kind(p) >= 4 {
                stack.extend(
                    r.iter()
                        .rev()
                        .filter(|&&c| c != NONE)
                        .map(|&c| u64::from(c)),
                );
            } else {
                let [t, det, ..] = r.map(f32::from_bits);
                if t != f32::INFINITY && det != 0.0 {
                    let t = t / det;
                    if best.is_none_or(|(b, _)| t < b) {
                        best = Some((t, p));
                    }
                }
            }
        }
        best
    }

    /// The nearest hit among a flat list, as a host structure gives it.
    fn listed(list: &[Triangle], ray: &Ray) -> Option<(f32, u64)> {
        let mut best: Option<(f32, u64)> = None;
        for t in list {
            let [n, det, ..] = bvh::triangle(&t.vertices, ray);
            if n != f32::INFINITY && det != 0.0 {
                let d = n / det;
                if best.is_none_or(|(b, _)| d < b) {
                    best = Some((d, t.pointer));
                }
            }
        }
        best
    }

    #[test]
    fn every_reachable_triangle_is_listed_once_in_child_order() {
        let (memory, s) = world();
        let got = flatten(s, &mut memory.reader(), 100);
        assert!(got.left.none(), "{:?}", got.left);
        let pointers: Vec<u64> = got.triangles.iter().map(|t| t.pointer).collect();
        assert_eq!(
            pointers,
            [at(0x140, 0), at(0x140, 1), at(0x180, 0), at(0x100, 0)].map(u64::from)
        );
        // The vertices are those the node test uses, in its order.
        for t in &got.triangles {
            let words = memory.0[&((t.pointer >> 3) << 6)];
            assert_eq!(
                t.vertices,
                bvh::triangle_vertices(&words, bvh::kind(t.pointer))
            );
        }
    }

    #[test]
    fn the_list_gives_the_hits_the_titles_walk_gives() {
        let (memory, s) = world();
        let list = flatten(s, &mut memory.reader(), 100).triangles;
        let mut hits = 0;
        for xi in -14..=14 {
            for yi in -6..=6 {
                for d in [[0.0, 0.0, 1.0], [0.05, -0.02, 1.0], [-0.1, 0.07, 1.0]] {
                    let ray = Ray::new([xi as f32 * 0.5, yi as f32 * 0.5, 0.0], d, 1000.0);
                    let (a, b) = (walked(&memory, s, &ray), listed(&list, &ray));
                    assert_eq!(a, b, "ray {ray:?}");
                    hits += usize::from(a.is_some());
                }
            }
        }
        assert!(hits > 40, "the rays should hit something: {hits}");
    }

    #[test]
    fn a_box_switched_off_or_missing_hides_what_is_under_it() {
        let (mut memory, s) = world();
        // The root's second box switched off: the near triangle is out of
        // reach of every ray, so it is not listed.
        let mut root = memory.0[&0x40];
        root[4 + 6] = f32::NAN.to_bits();
        memory.0.insert(0x40, root);
        let got = flatten(s, &mut memory.reader(), 100);
        assert!(
            got.triangles
                .iter()
                .all(|t| t.pointer != u64::from(at(0x100, 0)))
        );
        assert_eq!(got.triangles.len(), 3);
    }

    #[test]
    fn a_structure_written_over_is_walked_with_bounds() {
        let (mut memory, s) = world();
        // The 16-bit box names the root (a loop), a node past the end and
        // an instance.
        let mut b = memory.0[&0xc0];
        b[1] = at(0x40, 5);
        b[2] = at(0x4000, 0);
        b[3] = at(0x180, 6);
        // Every child gets the first one's bounds, so none is switched off.
        let mut bounds = bvh::boxes16(&b);
        for n in 1..4 {
            bounds[n] = bounds[0];
        }
        memory.0.insert(0xc0, box16(bvh::children(&b), bounds));
        let got = flatten(s, &mut memory.reader(), 100);
        assert_eq!(
            got.left,
            Left {
                outside: 1,
                again: 1,
                other: 1,
                unread: 0,
                stopped: 0
            }
        );
        // A limit stops the walk and says so.
        let short = flatten(s, &mut memory.reader(), 2);
        assert!(short.left.stopped > 0);
        assert!(short.triangles.len() < got.triangles.len());
    }

    /// An instance turned a quarter about y, then moved, written as the
    /// title's builder lays one out.
    pub(crate) fn instance_words(root: u32) -> [u32; 32] {
        // Object to world: x' = z + 10, y' = y + 20, z' = -x + 30.
        let to_world = [
            [0.0, 0.0, 1.0, 10.0],
            [0.0, 1.0, 0.0, 20.0],
            [-1.0, 0.0, 0.0, 30.0f32],
        ];
        // Its inverse: x = 30 - z', y = y' - 20, z = x' - 10.
        let to_object = [
            [0.0, 0.0, -1.0, 30.0],
            [0.0, 1.0, 0.0, -20.0],
            [1.0, 0.0, 0.0, -10.0f32],
        ];
        let mut w = [0u32; 32];
        for r in 0..3 {
            for c in 0..4 {
                w[4 * r + c] = to_world[r][c].to_bits();
            }
            w[16 + r] = to_object[r][3].to_bits();
            for c in 0..3 {
                w[19 + 3 * r + c] = to_object[r][c].to_bits();
            }
        }
        w[12] = 0x80 << 24 | 1234;
        w[13] = 0x01 << 24 | 7;
        w[14] = 1 << 30 | root;
        w[15] = (0x12_3456_7800u64 >> 8) as u32;
        w
    }

    #[test]
    fn an_instance_reads_as_the_trace_programs_use_it() {
        let i = Instance::read(&instance_words(at(0x40, 5)));
        assert_eq!(i.root, Some(at(0x40, 5)));
        assert_eq!(i.base, 0x12_3456_7800);
        assert_eq!((i.mask(), i.id_and_mask & 0xff_ffff), (0x80, 1234));
        assert_eq!(i.contribution_and_flags >> 24, 1);
        assert_eq!(i.inverse_error(), 0.0);
        // A world point at the object's (1, 2, 3) comes back to it.
        assert_eq!(i.to_object([13.0, 22.0, 29.0]), [1.0, 2.0, 3.0]);
        // Dwords 0-11 that are not the inverse of 16-27 show.
        let mut scaled = instance_words(0);
        scaled[0] = 2f32.to_bits();
        assert!(Instance::read(&scaled).inverse_error() > 0.5);
        // All root bits set: no bottom level.
        assert_eq!(Instance::read(&instance_words(ROOT_BITS)).root, None);
    }

    #[test]
    fn a_triangle_named_by_two_boxes_is_listed_once() {
        let (mut memory, s) = world();
        let mut root = memory.0[&0x40];
        // The root's third child: the near triangle again.
        root[2] = at(0x100, 0);
        for k in 0..6 {
            root[4 + 12 + k] = root[4 + 6 + k];
        }
        memory.0.insert(0x40, root);
        let got = flatten(s, &mut memory.reader(), 100);
        let near = got
            .triangles
            .iter()
            .filter(|t| t.pointer == u64::from(at(0x100, 0)))
            .count();
        assert_eq!(near, 1);
        assert!(got.left.none());
    }

    #[test]
    fn a_top_levels_instances_are_listed_in_child_order() {
        // Root (32-bit) over a 16-bit box and an instance; the 16-bit box
        // over two instances, a triangle, and a box switched off.
        let wide = [-1.0, -1.0, -1.0, 1.0, 1.0, 1.0];
        let mut m = HashMap::new();
        m.insert(
            0xc0,
            box16(
                [at(0x200, 6), at(0x280, 6), at(0x100, 0), at(0x300, 6)],
                [wide, wide, wide, OFF],
            ),
        );
        m.insert(
            0x40,
            box32(
                [at(0xc0, 4), at(0x100, 6), at(0x400, 6), at(0x200, 6)],
                [wide; 4],
            ),
        );
        let memory = Memory(m);
        let s = Structure {
            base: BASE,
            size: 0x380,
            root: u64::from(at(0x40, 5)),
        };
        let got = instances(s, &mut memory.reader(), 100);
        let want: Vec<u64> = [at(0x200, 6), at(0x280, 6), at(0x100, 6)]
            .map(u64::from)
            .to_vec();
        assert_eq!(got.pointers, want);
        // The triangle is another kind; 0x400 is past the end; 0x200 is
        // named twice and listed once.
        assert_eq!(
            got.left,
            Left {
                outside: 1,
                other: 1,
                ..Left::default()
            }
        );
        // Instances are not read: only the two boxes are.
        assert_eq!(instances(s, &mut memory.reader(), 2).pointers, want);
        assert!(instances(s, &mut memory.reader(), 1).left.stopped > 0);
    }
}
