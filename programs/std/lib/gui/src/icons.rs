//! Small pictures for buttons, files and programs, drawn from shapes at any size.

use crate::Rect;
use crate::canvas::{Canvas, rgb};
use crate::theme;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    Folder,
    File,
    TextFile,
    ImageFile,
    Program,
    Terminal,
    Gear,
    Monitor,
    Calculator,
    Widgets,
    Power,
    Restart,
    Logout,
    Camera,
    Info,
    Wired,
    Wifi,
    Back,
    Forward,
    Up,
    Refresh,
    Plus,
    Minus,
    Save,
    Open,
    Search,
    Trash,
    Home,
    Disk,
    Sun,
    Eye,
    Web,
    Speaker,
    SpeakerMuted,
}

/// Every icon, in the order of their numbers.
const ALL: [Icon; 34] = [
    Icon::Folder, Icon::File, Icon::TextFile, Icon::ImageFile, Icon::Program, Icon::Terminal, Icon::Gear, Icon::Monitor,
    Icon::Calculator, Icon::Widgets, Icon::Power, Icon::Restart, Icon::Logout, Icon::Camera, Icon::Info, Icon::Wired,
    Icon::Wifi, Icon::Back, Icon::Forward, Icon::Up, Icon::Refresh, Icon::Plus, Icon::Minus, Icon::Save, Icon::Open,
    Icon::Search, Icon::Trash, Icon::Home, Icon::Disk, Icon::Sun, Icon::Eye, Icon::Web,
    Icon::Speaker, Icon::SpeakerMuted,
];

impl Icon {
    /// For the window protocol.
    pub fn number(self) -> u32 {
        self as u32
    }

    pub fn from_number(n: u32) -> Icon {
        ALL.get(n as usize).copied().unwrap_or(Icon::Program)
    }
}

/// Draw `icon` in the square at the middle of `r`. Line icons are drawn in `ink`; the file and
/// program icons have their own colours.
pub fn draw(c: &mut Canvas, icon: Icon, r: Rect, ink: u32) {
    let side = r.w.min(r.h);
    if side <= 0 {
        return;
    }
    let (x0, y0) = ((r.x + (r.w - side) / 2) as f32, (r.y + (r.h - side) / 2) as f32);
    let u = side as f32 / 24.0;
    // Points and rectangles on a 24 by 24 grid.
    let p = |x: f32, y: f32| (x0 + x * u, y0 + y * u);
    let q = |x: f32, y: f32, w: f32, h: f32| {
        Rect::new((x0 + x * u).round() as i32, (y0 + y * u).round() as i32, (w * u).round().max(1.0) as i32, (h * u).round().max(1.0) as i32)
    };
    let rad = |v: f32| (v * u).round() as i32;
    let line = (1.9 * u).max(1.3);
    let white = rgb(0xF4, 0xF6, 0xFC);
    let path = |c: &mut Canvas, points: &[(f32, f32)], color: u32| {
        for pair in points.windows(2) {
            c.line(p(pair[0].0, pair[0].1), p(pair[1].0, pair[1].1), line, color);
        }
    };
    let arc = |c: &mut Canvas, cx: f32, cy: f32, radius: f32, from: f32, to: f32, color: u32| {
        let steps = 20;
        let at = |i: i32| {
            let a = (from + (to - from) * i as f32 / steps as f32).to_radians();
            p(cx + radius * a.cos(), cy + radius * a.sin())
        };
        for i in 0..steps {
            c.line(at(i), at(i + 1), line, color);
        }
    };
    // A sheet of paper with a folded corner.
    let sheet = |c: &mut Canvas| {
        c.rounded(q(4.0, 2.0, 16.0, 20.0), rad(3.0), rgb(0xD9, 0xDD, 0xEA));
        c.line(p(14.0, 2.5), p(19.5, 8.0), line, rgb(0x9C, 0xA4, 0xBC));
    };
    // The rounded tile a program's icon sits on.
    let tile = |c: &mut Canvas, top: u32, bottom: u32| c.gradient(q(1.0, 1.0, 22.0, 22.0), rad(6.0), top, bottom);
    match icon {
        Icon::Folder => {
            c.rounded(q(2.0, 4.0, 10.0, 6.0), rad(2.0), theme::accent_dark());
            c.rounded(q(2.0, 6.0, 20.0, 15.0), rad(2.5), theme::accent_dark());
            c.rounded(q(2.0, 9.0, 20.0, 12.0), rad(2.5), theme::accent());
        }
        Icon::File => sheet(c),
        Icon::TextFile => {
            sheet(c);
            for (y, w) in [(10.0, 8.0), (13.5, 10.0), (17.0, 7.0)] {
                c.fill(q(7.0, y, w, 1.4), rgb(0x6A, 0x72, 0x8C));
            }
        }
        Icon::ImageFile => {
            sheet(c);
            c.circle(p(9.0, 11.0).0, p(9.0, 11.0).1, 2.0 * u, rgb(0xF2, 0xB0, 0x3E));
            c.line(p(7.0, 18.0), p(11.0, 14.0), line, rgb(0x3E, 0x9E, 0x6E));
            c.line(p(11.0, 14.0), p(14.0, 17.0), line, rgb(0x3E, 0x9E, 0x6E));
            c.line(p(14.0, 17.0), p(17.0, 13.0), line, rgb(0x3E, 0x9E, 0x6E));
        }
        Icon::Program => {
            c.rounded(q(3.0, 4.0, 18.0, 16.0), rad(3.0), rgb(0x55, 0x5E, 0x7C));
            c.fill(q(3.0, 8.0, 18.0, 1.0), rgb(0x2A, 0x2F, 0x3F));
            path(c, &[(9.0, 11.0), (15.0, 14.0), (9.0, 17.0)], white);
        }
        Icon::Terminal => {
            tile(c, rgb(0x34, 0x3A, 0x50), rgb(0x12, 0x14, 0x1E));
            path(c, &[(6.0, 8.0), (10.5, 12.0), (6.0, 16.0)], rgb(0x5F, 0xD3, 0x8D));
            path(c, &[(12.5, 16.5), (18.0, 16.5)], white);
        }
        Icon::Gear => {
            tile(c, rgb(0x8A, 0x93, 0xB0), rgb(0x52, 0x5A, 0x74));
            let (cx, cy) = p(12.0, 12.0);
            for i in 0..8 {
                let a = i as f32 * std::f32::consts::FRAC_PI_4;
                c.line((cx + 4.0 * u * a.cos(), cy + 4.0 * u * a.sin()), (cx + 7.5 * u * a.cos(), cy + 7.5 * u * a.sin()), 3.0 * u, white);
            }
            c.circle(cx, cy, 5.8 * u, white);
            c.circle(cx, cy, 2.4 * u, rgb(0x6B, 0x73, 0x90));
        }
        Icon::Monitor => {
            tile(c, rgb(0x2F, 0x9E, 0x86), rgb(0x14, 0x52, 0x52));
            path(c, &[(4.0, 13.0), (8.0, 13.0), (10.0, 7.0), (13.5, 18.0), (16.0, 11.0), (20.0, 11.0)], white);
        }
        Icon::Calculator => {
            tile(c, rgb(0xF2, 0xA0, 0x54), rgb(0xB8, 0x5C, 0x2C));
            c.rounded(q(6.0, 4.5, 12.0, 4.5), rad(1.0), white);
            for row in 0..3 {
                for col in 0..3 {
                    c.rounded(q(6.0 + 4.4 * col as f32, 11.0 + 3.4 * row as f32, 3.2, 2.4), rad(0.8), white);
                }
            }
        }
        Icon::Widgets => {
            tile(c, rgb(0x9A, 0x7B, 0xF0), rgb(0x57, 0x3C, 0xA8));
            for (x, y) in [(5.5, 5.5), (13.0, 5.5), (5.5, 13.0)] {
                c.rounded(q(x, y, 5.5, 5.5), rad(1.5), white);
            }
            c.circle(p(15.75, 15.75).0, p(15.75, 15.75).1, 3.0 * u, white);
        }
        Icon::Power => {
            arc(c, 12.0, 13.0, 8.0, -55.0, 235.0, ink);
            path(c, &[(12.0, 3.0), (12.0, 11.0)], ink);
        }
        Icon::Restart => {
            arc(c, 12.0, 12.5, 7.5, -30.0, 275.0, ink);
            path(c, &[(12.0, 1.5), (16.0, 5.0), (12.0, 8.0)], ink);
        }
        Icon::Logout => {
            path(c, &[(10.0, 4.0), (4.0, 4.0), (4.0, 20.0), (10.0, 20.0)], ink);
            path(c, &[(9.0, 12.0), (20.0, 12.0)], ink);
            path(c, &[(16.0, 8.0), (20.0, 12.0), (16.0, 16.0)], ink);
        }
        Icon::Camera => {
            path(c, &[(3.0, 8.0), (7.0, 8.0), (9.0, 5.0), (15.0, 5.0), (17.0, 8.0), (21.0, 8.0), (21.0, 19.0), (3.0, 19.0), (3.0, 8.0)], ink);
            arc(c, 12.0, 13.0, 3.5, 0.0, 360.0, ink);
        }
        Icon::Info => {
            arc(c, 12.0, 12.0, 9.0, 0.0, 360.0, ink);
            path(c, &[(12.0, 11.0), (12.0, 16.5)], ink);
            c.circle(p(12.0, 7.5).0, p(12.0, 7.5).1, 1.4 * u, ink);
        }
        Icon::Wired => {
            path(c, &[(9.0, 4.0), (15.0, 4.0), (15.0, 9.0), (9.0, 9.0), (9.0, 4.0)], ink);
            path(c, &[(3.0, 16.0), (8.0, 16.0), (8.0, 20.0), (3.0, 20.0), (3.0, 16.0)], ink);
            path(c, &[(16.0, 16.0), (21.0, 16.0), (21.0, 20.0), (16.0, 20.0), (16.0, 16.0)], ink);
            path(c, &[(12.0, 9.0), (12.0, 12.5)], ink);
            path(c, &[(5.5, 16.0), (5.5, 12.5), (18.5, 12.5), (18.5, 16.0)], ink);
        }
        Icon::Wifi => {
            for radius in [14.0, 9.5, 5.0] {
                arc(c, 12.0, 19.0, radius, 225.0, 315.0, ink);
            }
            c.circle(p(12.0, 18.5).0, p(12.0, 18.5).1, 1.8 * u, ink);
        }
        Icon::Back => path(c, &[(15.0, 5.0), (8.0, 12.0), (15.0, 19.0)], ink),
        Icon::Forward => path(c, &[(9.0, 5.0), (16.0, 12.0), (9.0, 19.0)], ink),
        Icon::Up => {
            path(c, &[(5.0, 11.0), (12.0, 4.0), (19.0, 11.0)], ink);
            path(c, &[(12.0, 5.0), (12.0, 20.0)], ink);
        }
        Icon::Refresh => {
            arc(c, 12.0, 12.0, 7.5, 20.0, 320.0, ink);
            path(c, &[(19.5, 3.5), (19.0, 8.5), (14.0, 8.0)], ink);
        }
        Icon::Plus => {
            path(c, &[(12.0, 5.0), (12.0, 19.0)], ink);
            path(c, &[(5.0, 12.0), (19.0, 12.0)], ink);
        }
        Icon::Minus => path(c, &[(5.0, 12.0), (19.0, 12.0)], ink),
        Icon::Save => {
            path(c, &[(4.0, 4.0), (17.0, 4.0), (20.0, 7.0), (20.0, 20.0), (4.0, 20.0), (4.0, 4.0)], ink);
            path(c, &[(8.0, 4.0), (8.0, 9.0), (15.0, 9.0), (15.0, 4.0)], ink);
            path(c, &[(8.0, 20.0), (8.0, 14.0), (16.0, 14.0), (16.0, 20.0)], ink);
        }
        Icon::Open => {
            path(c, &[(3.0, 19.0), (3.0, 5.0), (9.0, 5.0), (11.0, 8.0), (19.0, 8.0), (19.0, 11.0)], ink);
            path(c, &[(3.0, 19.0), (6.5, 11.0), (22.0, 11.0), (18.5, 19.0), (3.0, 19.0)], ink);
        }
        Icon::Search => {
            arc(c, 10.0, 10.0, 6.0, 0.0, 360.0, ink);
            path(c, &[(14.5, 14.5), (20.0, 20.0)], ink);
        }
        Icon::Trash => {
            path(c, &[(4.0, 7.0), (20.0, 7.0)], ink);
            path(c, &[(9.0, 7.0), (10.0, 4.0), (14.0, 4.0), (15.0, 7.0)], ink);
            path(c, &[(6.0, 7.0), (7.5, 20.0), (16.5, 20.0), (18.0, 7.0)], ink);
            path(c, &[(10.0, 11.0), (10.3, 16.0)], ink);
            path(c, &[(14.0, 11.0), (13.7, 16.0)], ink);
        }
        Icon::Home => {
            path(c, &[(3.0, 11.0), (12.0, 3.5), (21.0, 11.0)], ink);
            path(c, &[(5.5, 9.5), (5.5, 20.0), (18.5, 20.0), (18.5, 9.5)], ink);
            path(c, &[(10.0, 20.0), (10.0, 14.0), (14.0, 14.0), (14.0, 20.0)], ink);
        }
        Icon::Disk => {
            c.rounded(q(2.0, 6.0, 20.0, 12.0), rad(3.0), rgb(0x8A, 0x93, 0xB0));
            c.fill(q(4.0, 13.0, 16.0, 1.0), rgb(0x52, 0x5A, 0x74));
            c.circle(p(18.0, 15.5).0, p(18.0, 15.5).1, 1.2 * u, rgb(0x5F, 0xD3, 0x8D));
        }
        Icon::Sun => {
            arc(c, 12.0, 12.0, 4.0, 0.0, 360.0, ink);
            for i in 0..8 {
                let a = i as f32 * std::f32::consts::FRAC_PI_4;
                c.line(p(12.0 + 7.0 * a.cos(), 12.0 + 7.0 * a.sin()), p(12.0 + 10.0 * a.cos(), 12.0 + 10.0 * a.sin()), line, ink);
            }
        }
        Icon::Web => {
            // A globe: the outline, two meridians and the parallels.
            c.circle(p(12.0, 12.0).0, p(12.0, 12.0).1, 9.5 * u, rgb(0x3D, 0x6F, 0xC9));
            arc(c, 12.0, 12.0, 9.5, 0.0, 360.0, white);
            path(c, &[(12.0, 2.5), (12.0, 21.5)], white);
            path(c, &[(2.5, 12.0), (21.5, 12.0)], white);
            arc(c, 18.0, 12.0, 11.2, 122.0, 238.0, white);
            arc(c, 6.0, 12.0, 11.2, -58.0, 58.0, white);
        }
        Icon::Speaker | Icon::SpeakerMuted => {
            // The cone, then sound waves or, when it is muted, a cross.
            path(c, &[(3.5, 9.5), (7.5, 9.5), (12.5, 5.0), (12.5, 19.0), (7.5, 14.5), (3.5, 14.5), (3.5, 9.5)], ink);
            if icon == Icon::Speaker {
                arc(c, 12.5, 12.0, 5.0, -48.0, 48.0, ink);
                arc(c, 12.5, 12.0, 9.0, -48.0, 48.0, ink);
            } else {
                path(c, &[(16.0, 9.0), (21.5, 15.0)], ink);
                path(c, &[(21.5, 9.0), (16.0, 15.0)], ink);
            }
        }
        Icon::Eye => {
            arc(c, 12.0, 19.0, 11.0, 222.0, 318.0, ink);
            arc(c, 12.0, 5.0, 11.0, 42.0, 138.0, ink);
            c.circle(p(12.0, 12.0).0, p(12.0, 12.0).1, 3.0 * u, ink);
        }
    }
}

/// The icon for a file, by its name and whether it is a directory or can be run.
pub fn for_file(name: &str, is_dir: bool, executable: bool) -> Icon {
    if is_dir {
        return Icon::Folder;
    }
    let extension = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    match extension.as_str() {
        "png" | "ppm" => Icon::ImageFile,
        "txt" | "md" | "rs" | "c" | "h" | "toml" | "conf" | "sh" | "log" | "json" | "py" | "service" => Icon::TextFile,
        _ if executable => Icon::Program,
        _ => Icon::File,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_round_trip() {
        for (i, icon) in ALL.iter().enumerate() {
            assert_eq!((icon.number(), Icon::from_number(i as u32)), (i as u32, *icon));
        }
        assert_eq!(Icon::from_number(999), Icon::Program);
    }
}
