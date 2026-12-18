//! The selection region: a closed outline over the overlay's own ink, never app content.

use crate::coverage::clip;
use crate::group::Bounds;
use crate::ink::Point;

/// A selection outline. Two points make the rectangle they span; three or more make a polygon.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Region {
    poly: Vec<Point>,
}

impl Region {
    /// `None` for fewer than two points.
    pub fn new(pts: &[Point]) -> Option<Self> {
        match pts {
            [] | [_] => None,
            [a, b] => Some(Self { poly: vec![*a, Point::new(b.x, a.y), *b, Point::new(a.x, b.y)] }),
            _ => Some(Self { poly: pts.to_vec() }),
        }
    }

    /// The outline's points, closed by the renderer.
    pub fn outline(&self) -> &[Point] {
        &self.poly
    }

    /// The outline's bounding box.
    pub fn bbox(&self) -> Bounds {
        let first = self.poly.first().copied().unwrap_or_default();
        self.poly.iter().fold(Bounds { min: first, max: first }, |b, p| b.union(Bounds { min: *p, max: *p }))
    }

    /// The top-left of the outline's bounding box: the paste anchor.
    pub fn anchor(&self) -> Point {
        self.bbox().min
    }

    pub fn translate(&mut self, d: Point) {
        self.poly.iter_mut().for_each(|p| *p = p.offset(d));
    }

    /// The box is wholly inside: its corners are, and no edge of the outline crosses it.
    pub fn contains_rect(&self, b: Bounds) -> bool {
        let corners = [b.min, Point::new(b.max.x, b.min.y), b.max, Point::new(b.min.x, b.max.y)];
        let n = self.poly.len();
        corners.iter().all(|p| self.contains(*p))
            && (0..n).all(|i| match (self.poly.get(i), self.poly.get((i + 1) % n)) {
                (Some(a), Some(z)) => clip(*a, *z, b.min, b.max).is_none(),
                _ => true,
            })
    }

    /// Even-odd point-in-polygon; points on an edge may fall either way.
    pub fn contains(&self, p: Point) -> bool {
        let n = self.poly.len();
        let mut inside = false;
        for i in 0..n {
            let (Some(a), Some(b)) = (self.poly.get(i), self.poly.get((i + n - 1) % n)) else { continue };
            if (a.y > p.y) != (b.y > p.y) && p.x < (b.x - a.x) * (p.y - a.y) / (b.y - a.y) + a.x {
                inside = !inside;
            }
        }
        inside
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_points_make_a_rectangle() {
        let r = Region::new(&[Point::new(10.0, 10.0), Point::new(20.0, 30.0)]).unwrap();
        assert_eq!(r.outline().len(), 4);
        assert!(r.contains(Point::new(15.0, 20.0)));
        assert!(!r.contains(Point::new(25.0, 20.0)));
        assert_eq!(r.anchor(), Point::new(10.0, 10.0));
        assert!(Region::new(&[Point::new(1.0, 1.0)]).is_none());
    }

    #[test]
    fn a_box_is_inside_only_when_no_edge_crosses_it() {
        // A U shape: the notch's box has its corners inside the arms' span but is not inside.
        let u = [(0.0, 0.0), (30.0, 0.0), (30.0, 30.0), (20.0, 30.0), (20.0, 10.0), (10.0, 10.0), (10.0, 30.0), (0.0, 30.0)];
        let r = Region::new(&u.map(|(x, y)| Point::new(x, y))).unwrap();
        let bx = |x0, y0, x1, y1| Bounds { min: Point::new(x0, y0), max: Point::new(x1, y1) };
        assert!(r.contains_rect(bx(1.0, 1.0, 29.0, 9.0)));
        assert!(!r.contains_rect(bx(5.0, 5.0, 25.0, 25.0)), "the notch crosses it");
        assert!(r.contains_rect(bx(1.0, 12.0, 9.0, 29.0)));
    }

    #[test]
    fn polygons_use_even_odd() {
        let tri = Region::new(&[Point::new(0.0, 0.0), Point::new(10.0, 0.0), Point::new(0.0, 10.0)]).unwrap();
        assert!(tri.contains(Point::new(2.0, 2.0)));
        assert!(!tri.contains(Point::new(8.0, 8.0)));
    }
}
