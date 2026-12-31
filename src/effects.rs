use serde::Deserialize;

/// A built-in shader effect. Its code returns premultiplied color.
#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Effect {
    Vignette,
    Grain,
    LinearGradient,
    RadialGradient,
}

const BLACK: &[f64] = &[0.0, 0.0, 0.0, 1.0];
const WHITE: &[f64] = &[1.0; 4];

impl Effect {
    pub fn code(self) -> &'static str {
        match self {
            Effect::Vignette => {
                "let d = length((uv - 0.5) * 2.0);
                 let k = smoothstep(inner, outer, d) * amount * color.a;
                 return vec4f(color.rgb * k, k);"
            }
            Effect::Grain => {
                "let p = floor(px / max(size_px, 1.0));
                 let n = (hash(p + vec2f(frame * 13.1, frame * 7.7)) - 0.5) * 2.0;
                 return vec4f(vec3f(n * amount), 0.0);"
            }
            Effect::LinearGradient => {
                "let dir = point_b - point_a;
                 let k = clamp(dot(uv - point_a, dir) / max(dot(dir, dir), 1e-6), 0.0, 1.0);
                 let c = mix(color_a, color_b, k);
                 return vec4f(c.rgb * c.a, c.a);"
            }
            Effect::RadialGradient => {
                "let d = length((uv - center) / max(radius, vec2f(1e-6)));
                 let k = smoothstep(inner, 1.0, d);
                 let c = mix(color_a, color_b, k);
                 return vec4f(c.rgb * c.a, c.a);"
            }
        }
    }

    /// Every param the effect takes, with its default.
    pub fn params(self) -> &'static [(&'static str, &'static [f64])] {
        match self {
            Effect::Vignette => &[("amount", &[0.5]), ("color", BLACK), ("inner", &[0.4]), ("outer", &[1.5])],
            Effect::Grain => &[("amount", &[0.04]), ("size_px", &[1.0])],
            Effect::LinearGradient => {
                &[("point_a", &[0.5, 0.0]), ("point_b", &[0.5, 1.0]), ("color_a", BLACK), ("color_b", WHITE)]
            }
            Effect::RadialGradient => &[
                ("center", &[0.5, 0.5]),
                ("radius", &[0.5, 0.5]),
                ("inner", &[0.0]),
                ("color_a", WHITE),
                ("color_b", BLACK),
            ],
        }
    }
}
