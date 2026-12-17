//! The web app, embedded at compile time. No build step: these are the
//! hand-written source files.

macro_rules! assets {
    ($($name:literal => $mime:literal),* $(,)?) => {
        /// `(path under /ui/assets, bytes, content type)` of every file.
        pub const FILES: &[(&str, &[u8], &str)] = &[
            $(($name, include_bytes!(concat!("../assets/", $name)), $mime)),*
        ];
    };
}

assets! {
    "index.html" => "text/html; charset=utf-8",
    "app.css" => "text/css; charset=utf-8",
    "favicon.svg" => "image/svg+xml",
    "app.js" => "text/javascript; charset=utf-8",
    "api.js" => "text/javascript; charset=utf-8",
    "dom.js" => "text/javascript; charset=utf-8",
    "yaml.js" => "text/javascript; charset=utf-8",
    "docedit.js" => "text/javascript; charset=utf-8",
    "plans.js" => "text/javascript; charset=utf-8",
    "planform.js" => "text/javascript; charset=utf-8",
    "fields.js" => "text/javascript; charset=utf-8",
    "comms.js" => "text/javascript; charset=utf-8",
    "manager.js" => "text/javascript; charset=utf-8",
    "flow.js" => "text/javascript; charset=utf-8",
    "selector.js" => "text/javascript; charset=utf-8",
    "projects.js" => "text/javascript; charset=utf-8",
    "skills.js" => "text/javascript; charset=utf-8",
    "trace.js" => "text/javascript; charset=utf-8",
    "lanes.js" => "text/javascript; charset=utf-8",
    "usage.js" => "text/javascript; charset=utf-8",
    "history.js" => "text/javascript; charset=utf-8",
}

/// Look up an embedded file by its path under `/ui/assets/`.
pub fn get(path: &str) -> Option<(&'static [u8], &'static str)> {
    FILES
        .iter()
        .find(|(name, _, _)| *name == path)
        .map(|(_, body, mime)| (*body, *mime))
}
