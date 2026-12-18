//! Sensor fusion in plain Rust (no threads, no clock: the caller gives the time step).
//!
//! Frames: the Android sensor frame (x right, y up the screen, z out of the screen) for the device, ENU (x east, y north, z up) for the
//! world. A quaternion `q = (w, x, y, z)` rotates DEVICE vectors into WORLD ones: `v_world = q * v_device * q^-1`.
//!
//! * [`Mahony`]: complementary orientation filter, IMU (accelerometer + gyroscope: the "game" rotation vector, yaw
//!   free-running) and MARG (+ magnetometer: the absolute rotation vector) variants. Converges from any attitude (the first sample
//!   seeds the filter with the TRIAD solution), so a device that starts tilted does not spend seconds walking to gravity.
//! * [`triad`]: absolute attitude from one accelerometer + one magnetometer sample (the geomagnetic rotation vector, and the seed).
//! * [`GravityFilter`]: gravity / linear acceleration from the accelerometer alone (single pole low pass).
//! * [`orientation_degrees`]: azimuth / pitch / roll (the deprecated `TYPE_ORIENTATION`).

pub type V3 = [f32; 3];

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Quat {
    pub w: f32,
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

pub const IDENTITY: Quat = Quat { w: 1.0, x: 0.0, y: 0.0, z: 0.0 };

impl Quat {
    pub fn norm(self) -> f32 {
        (self.w * self.w + self.x * self.x + self.y * self.y + self.z * self.z).sqrt()
    }

    pub fn normalized(self) -> Quat {
        let n = self.norm();
        if n < 1e-9 {
            return IDENTITY;
        }
        Quat { w: self.w / n, x: self.x / n, y: self.y / n, z: self.z / n }
    }

    pub fn conj(self) -> Quat {
        Quat { w: self.w, x: -self.x, y: -self.y, z: -self.z }
    }

    pub fn mul(self, o: Quat) -> Quat {
        Quat {
            w: self.w * o.w - self.x * o.x - self.y * o.y - self.z * o.z,
            x: self.w * o.x + self.x * o.w + self.y * o.z - self.z * o.y,
            y: self.w * o.y - self.x * o.z + self.y * o.w + self.z * o.x,
            z: self.w * o.z + self.x * o.y - self.y * o.x + self.z * o.w,
        }
    }

    /// Rotates a device vector into the world frame.
    pub fn rotate(self, v: V3) -> V3 {
        let p = Quat { w: 0.0, x: v[0], y: v[1], z: v[2] };
        let r = self.mul(p).mul(self.conj());
        [r.x, r.y, r.z]
    }

    /// Rotates a world vector into the device frame.
    pub fn rotate_inv(self, v: V3) -> V3 {
        self.conj().rotate(v)
    }

    pub fn from_axis_angle(axis: V3, angle: f32) -> Quat {
        let n = norm(axis);
        if n < 1e-9 {
            return IDENTITY;
        }
        let (s, c) = (angle / 2.0).sin_cos();
        Quat { w: c, x: axis[0] / n * s, y: axis[1] / n * s, z: axis[2] / n * s }
    }

    /// Rotation matrix, row major, mapping device vectors to world vectors (`SensorManager.getRotationMatrixFromVector`).
    pub fn matrix(self) -> [f32; 9] {
        let Quat { w, x, y, z } = self;
        [
            1.0 - 2.0 * (y * y + z * z),
            2.0 * (x * y - w * z),
            2.0 * (x * z + w * y),
            2.0 * (x * y + w * z),
            1.0 - 2.0 * (x * x + z * z),
            2.0 * (y * z - w * x),
            2.0 * (x * z - w * y),
            2.0 * (y * z + w * x),
            1.0 - 2.0 * (x * x + y * y),
        ]
    }

    /// The angle (radians) between two orientations.
    pub fn angle_to(self, o: Quat) -> f32 {
        let d = self.conj().mul(o).normalized();
        2.0 * d.w.abs().min(1.0).acos()
    }
}

pub fn norm(v: V3) -> f32 {
    (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt()
}

pub fn cross(a: V3, b: V3) -> V3 {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

pub fn dot(a: V3, b: V3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn unit(v: V3) -> Option<V3> {
    let n = norm(v);
    (n > 1e-6).then(|| [v[0] / n, v[1] / n, v[2] / n])
}

/// Absolute attitude from one accelerometer sample (specific force, up when at rest) and one magnetometer sample: the world's up is the
/// accelerometer direction, east = mag x up, north = up x east. `None` when degenerate (free fall, or the field parallel to gravity).
pub fn triad(acc: V3, mag: V3) -> Option<Quat> {
    let up = unit(acc)?;
    let east = unit(cross(mag, up))?;
    let north = cross(up, east);
    // rows of the device->world matrix are the world axes expressed in the device frame
    let m = [east[0], east[1], east[2], north[0], north[1], north[2], up[0], up[1], up[2]];
    Some(from_matrix(m))
}

/// Attitude from the accelerometer alone: the smallest rotation that takes device up to world up (yaw 0).
pub fn tilt_only(acc: V3) -> Option<Quat> {
    let up = unit(acc)?;
    // rotation taking `up` (device frame) to world +z
    let z = [0.0, 0.0, 1.0];
    let axis = cross(up, z);
    let s = norm(axis);
    let c = dot(up, z);
    if s < 1e-6 {
        return Some(if c > 0.0 { IDENTITY } else { Quat { w: 0.0, x: 1.0, y: 0.0, z: 0.0 } });
    }
    // q rotates device vectors to the world: device `up` -> world z
    Some(Quat::from_axis_angle(axis, s.atan2(c)))
}

/// Matrix (row major, device -> world) to quaternion.
pub fn from_matrix(m: [f32; 9]) -> Quat {
    let tr = m[0] + m[4] + m[8];
    let q = if tr > 0.0 {
        let s = (tr + 1.0).sqrt() * 2.0;
        Quat { w: 0.25 * s, x: (m[7] - m[5]) / s, y: (m[2] - m[6]) / s, z: (m[3] - m[1]) / s }
    } else if m[0] > m[4] && m[0] > m[8] {
        let s = (1.0 + m[0] - m[4] - m[8]).sqrt() * 2.0;
        Quat { w: (m[7] - m[5]) / s, x: 0.25 * s, y: (m[1] + m[3]) / s, z: (m[2] + m[6]) / s }
    } else if m[4] > m[8] {
        let s = (1.0 + m[4] - m[0] - m[8]).sqrt() * 2.0;
        Quat { w: (m[2] - m[6]) / s, x: (m[1] + m[3]) / s, y: 0.25 * s, z: (m[5] + m[7]) / s }
    } else {
        let s = (1.0 + m[8] - m[0] - m[4]).sqrt() * 2.0;
        Quat { w: (m[3] - m[1]) / s, x: (m[2] + m[6]) / s, y: (m[5] + m[7]) / s, z: 0.25 * s }
    };
    q.normalized()
}

/// Mahony's explicit complementary filter on SO(3): the gyro is integrated and the attitude is pulled towards the accelerometer's
/// gravity (and the magnetometer's field, when there is one) with a proportional gain. Chosen over Mahony's gradient descent because
/// the error terms are plain cross products in the device frame (easy to get right and to test) and it needs no step size tuned per
/// rate. `kp` (1/s) is the correction bandwidth: about 1/kp seconds to remove an error.
#[derive(Debug, Clone)]
pub struct Mahony {
    pub q: Quat,
    pub kp: f32,
    seeded: bool,
}

impl Mahony {
    pub fn new(kp: f32) -> Mahony {
        Mahony { q: IDENTITY, kp, seeded: false }
    }

    pub fn is_seeded(&self) -> bool {
        self.seeded
    }

    pub fn reset(&mut self) {
        self.q = IDENTITY;
        self.seeded = false;
    }

    /// Gyro (rad/s) + accelerometer. The world's yaw is whatever the seed or the gyro integration made it.
    pub fn update_imu(&mut self, gyro: V3, acc: V3, dt: f32) {
        if !self.seeded {
            if let Some(q) = tilt_only(acc) {
                self.q = q;
                self.seeded = true;
            }
            return;
        }
        self.step(gyro, acc, None, dt);
    }

    /// Gyro + accelerometer + magnetometer (any unit): the absolute rotation vector.
    pub fn update_marg(&mut self, gyro: V3, acc: V3, mag: V3, dt: f32) {
        if !self.seeded {
            if let Some(q) = triad(acc, mag) {
                self.q = q;
                self.seeded = true;
            }
            return;
        }
        self.step(gyro, acc, Some(mag), dt);
    }

    fn step(&mut self, gyro: V3, acc: V3, mag: Option<V3>, dt: f32) {
        let mut w = gyro;
        if let Some(a) = unit(acc) {
            // where the filter thinks "up" is, in the device frame
            let u = self.q.rotate_inv([0.0, 0.0, 1.0]);
            let e = cross(a, u);
            for i in 0..3 {
                w[i] += self.kp * e[i];
            }
            if let Some(m) = mag.and_then(unit) {
                // the field's horizontal / vertical components from the current estimate, then where that field points in the device frame
                let h = self.q.rotate(m);
                let b = [0.0, (h[0] * h[0] + h[1] * h[1]).sqrt(), h[2]];
                let est = self.q.rotate_inv(b);
                let em = cross(m, est);
                for i in 0..3 {
                    w[i] += 3.0 * self.kp * em[i]; // the horizontal part of a dipping field is small: yaw needs the weight
                }
            }
        }
        let d = Quat { w: 0.0, x: w[0], y: w[1], z: w[2] };
        let qd = self.q.mul(d);
        let q = self.q;
        self.q = Quat { w: q.w + 0.5 * qd.w * dt, x: q.x + 0.5 * qd.x * dt, y: q.y + 0.5 * qd.y * dt, z: q.z + 0.5 * qd.z * dt }.normalized();
    }
}

/// Gravity and linear acceleration from the accelerometer alone: a single pole low pass with time constant `tau` seconds.
#[derive(Debug, Clone)]
pub struct GravityFilter {
    pub tau: f32,
    g: Option<V3>,
}

impl GravityFilter {
    pub fn new(tau: f32) -> GravityFilter {
        GravityFilter { tau, g: None }
    }

    /// Returns `(gravity, linear acceleration)`; the first sample is taken as pure gravity.
    pub fn update(&mut self, acc: V3, dt: f32) -> (V3, V3) {
        let g = match self.g {
            None => acc,
            Some(g) => {
                let a = self.tau / (self.tau + dt.max(0.0));
                [a * g[0] + (1.0 - a) * acc[0], a * g[1] + (1.0 - a) * acc[1], a * g[2] + (1.0 - a) * acc[2]]
            }
        };
        self.g = Some(g);
        (g, [acc[0] - g[0], acc[1] - g[1], acc[2] - g[2]])
    }

    pub fn reset(&mut self) {
        self.g = None;
    }
}

/// `SensorManager.getOrientation(R)` in degrees, azimuth wrapped into [0, 360): (azimuth, pitch, roll).
pub fn orientation_degrees(q: Quat) -> V3 {
    let r = q.matrix();
    // R of getRotationMatrix maps device -> world with world (east, north, up): same as ours
    let rad = 180.0 / std::f32::consts::PI;
    let mut az = r[1].atan2(r[4]) * rad;
    if az < 0.0 {
        az += 360.0;
    }
    let pitch = (-r[7]).clamp(-1.0, 1.0).asin() * rad;
    let roll = (-r[6]).atan2(r[8]) * rad;
    [az, pitch, roll]
}

#[cfg(test)]
mod tests {
    use super::*;

    const G: f32 = 9.80665;

    /// The sensor readings a device at attitude `q` at rest would produce in a field with the given earth components (north, up) in uT.
    fn readings(q: Quat, mag_n: f32, mag_up: f32) -> (V3, V3) {
        (q.rotate_inv([0.0, 0.0, G]), q.rotate_inv([0.0, mag_n, mag_up]))
    }

    fn some_attitudes() -> Vec<Quat> {
        let mut v = vec![IDENTITY];
        for (axis, deg) in [([1.0, 0.0, 0.0], 30.0), ([0.0, 1.0, 0.0], -45.0), ([0.0, 0.0, 1.0], 120.0), ([1.0, 1.0, 0.0], 80.0), ([0.3, -0.5, 0.8], 200.0)] {
            v.push(Quat::from_axis_angle(axis, deg * std::f32::consts::PI / 180.0));
        }
        // a few composed ones
        v.push(Quat::from_axis_angle([0.0, 0.0, 1.0], 1.0).mul(Quat::from_axis_angle([1.0, 0.0, 0.0], 0.7)));
        v
    }

    #[test]
    fn triad_recovers_any_attitude_at_rest() {
        for q in some_attitudes() {
            let (a, m) = readings(q, 20.0, -42.0);
            let est = triad(a, m).unwrap();
            assert!(est.angle_to(q) < 1e-3, "{q:?} -> {est:?}: {}", est.angle_to(q));
        }
    }

    #[test]
    fn marg_converges_to_the_true_attitude_from_a_wrong_start() {
        for q in some_attitudes() {
            let (a, m) = readings(q, 20.0, -42.0);
            let mut f = Mahony::new(2.0);
            // start 52 degrees off the truth, then run: the filter must walk back to q
            f.q = q.mul(Quat::from_axis_angle([0.2, 0.4, 0.7], 0.9)); // 52 degrees off
            f.seeded = true;
            for _ in 0..1500 {
                f.update_marg([0.0; 3], a, m, 0.01);
            }
            assert!(f.q.angle_to(q) < 0.02, "attitude {q:?}: error {} rad", f.q.angle_to(q));
        }
    }

    #[test]
    fn imu_finds_gravity_and_leaves_yaw_alone() {
        let q = Quat::from_axis_angle([0.0, 0.0, 1.0], 1.2).mul(Quat::from_axis_angle([1.0, 0.0, 0.0], 0.6));
        let (a, _) = readings(q, 20.0, -42.0);
        let mut f = Mahony::new(2.0);
        for _ in 0..500 {
            f.update_imu([0.0; 3], a, 0.01);
        }
        // the estimated world "up" seen from the device is gravity, whatever the yaw is
        let up = f.q.rotate_inv([0.0, 0.0, 1.0]);
        let want = [a[0] / G, a[1] / G, a[2] / G];
        assert!(norm([up[0] - want[0], up[1] - want[1], up[2] - want[2]]) < 1e-3, "{up:?} vs {want:?}");
    }

    #[test]
    fn gyro_integration_tracks_a_rotation_about_z() {
        // flat device, turning at 1 rad/s about its z axis for 1.5 s with accelerometer = gravity (flat)
        let mut f = Mahony::new(1.0);
        f.update_imu([0.0; 3], [0.0, 0.0, G], 0.01);
        for _ in 0..150 {
            f.update_imu([0.0, 0.0, 1.0], [0.0, 0.0, G], 0.01);
        }
        let want = Quat::from_axis_angle([0.0, 0.0, 1.0], 1.5);
        assert!(f.q.angle_to(want) < 0.02, "yaw error {}", f.q.angle_to(want));
    }

    #[test]
    fn marg_follows_a_moving_device_within_three_degrees() {
        // a device that rolls about x, then yaws about z, with consistent accelerometer, gyro and magnetometer readings (100 Hz, 6 s)
        let dt = 0.01f32;
        let mut truth = Quat::from_axis_angle([0.0, 0.0, 1.0], 0.5);
        let mut f = Mahony::new(2.0);
        let mut worst = 0f32;
        for i in 0..600 {
            let t = i as f32 * dt;
            // body rates: 0.8 rad/s about x for 3 s, then 0.6 rad/s about z
            let w: V3 = if t < 3.0 { [0.8, 0.0, 0.0] } else { [0.0, 0.0, 0.6] };
            let d = Quat { w: 0.0, x: w[0], y: w[1], z: w[2] };
            let qd = truth.mul(d);
            truth = Quat { w: truth.w + 0.5 * qd.w * dt, x: truth.x + 0.5 * qd.x * dt, y: truth.y + 0.5 * qd.y * dt, z: truth.z + 0.5 * qd.z * dt }.normalized();
            let (a, m) = readings(truth, 20.0, -42.0);
            f.update_marg(w, a, m, dt);
            if t > 1.0 {
                worst = worst.max(f.q.angle_to(truth));
            }
        }
        assert!(worst < 3.0f32.to_radians(), "worst error {} deg", worst.to_degrees());
    }

    #[test]
    fn tilt_only_matches_gravity_and_has_zero_yaw_for_flat() {
        let q = tilt_only([0.0, 0.0, G]).unwrap();
        assert!(q.angle_to(IDENTITY) < 1e-5);
        let q = Quat::from_axis_angle([1.0, 0.0, 0.0], 0.5);
        let (a, _) = readings(q, 0.0, 0.0);
        let t = tilt_only(a).unwrap();
        let up = t.rotate_inv([0.0, 0.0, 1.0]);
        assert!(norm([up[0] - a[0] / G, up[1] - a[1] / G, up[2] - a[2] / G]) < 1e-4);
    }

    #[test]
    fn gravity_filter_splits_a_shake_from_gravity() {
        let mut f = GravityFilter::new(0.5);
        let mut last = ([0.0; 3], [0.0; 3]);
        // 4 s at rest, flat
        for _ in 0..400 {
            last = f.update([0.0, 0.0, G], 0.01);
        }
        assert!((last.0[2] - G).abs() < 1e-3 && norm(last.1) < 1e-3);
        // an impulse of 5 m/s2 on x is linear acceleration, gravity barely moves
        let (g, l) = f.update([5.0, 0.0, G], 0.01);
        assert!((l[0] - 5.0).abs() < 0.2 && g[0].abs() < 0.2);
    }

    #[test]
    fn orientation_flat_facing_north_is_zero_and_east_is_ninety() {
        let o = orientation_degrees(IDENTITY);
        assert!(o[0].abs() < 1e-3 && o[1].abs() < 1e-3 && o[2].abs() < 1e-3, "{o:?}");
        // device y axis pointing east = a clockwise quarter turn seen from above = azimuth 90
        let q = Quat::from_axis_angle([0.0, 0.0, 1.0], -std::f32::consts::FRAC_PI_2);
        let o = orientation_degrees(q);
        assert!((o[0] - 90.0).abs() < 1e-2, "{o:?}");
        // device y axis towards west -> 270
        let q = Quat::from_axis_angle([0.0, 0.0, 1.0], std::f32::consts::FRAC_PI_2);
        assert!((orientation_degrees(q)[0] - 270.0).abs() < 1e-2);
    }

    #[test]
    fn free_fall_does_not_blow_up() {
        let mut f = Mahony::new(2.0);
        f.update_imu([0.0; 3], [0.0, 0.0, G], 0.01);
        for _ in 0..100 {
            f.update_imu([0.1, 0.0, 0.0], [0.0; 3], 0.01);
        }
        assert!((f.q.norm() - 1.0).abs() < 1e-4);
    }
}

