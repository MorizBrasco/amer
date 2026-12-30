//! The game on a PC.
//!
//! The game's program was built for a console: its engine speaks to that one's graphics chip, memory, files, sound and system. Here is what stands in
//! the place of all these parts, inside the program: PC code that does what the engine asks for with Windows, Direct3D 12 and nothing else. Nothing is
//! translated on the way, and nothing here knows what the console would have done with an answer.
//!
//! * [`start`]: from Windows' first call into our library to the engine's own entry point.
//! * [`render`]: everything that is drawn (`docs/PC_RENDER.md`).
//! * [`system`]: memory, files, saves, the user, the window, threads, the network (`docs/PC_SYSTEM.md`). Input and sound are crates of their own
//!   (`hustler-input`, `hustler-sound`).
//! * [`engine`]: what is changed in the engine itself: mistakes of its own, sizes, and what the settings ask of it. [`settings`]: the player's file.
//!   [`scale`]: the size it draws in.
//! * [`panels`]: figures and the settings' menu over the picture. [`pc_config`]: the settings in the game's own menu.
//! * [`move_in`]: what a player brings along from the program before this one.
//! * [`scene`]: scripted scenes for tests. [`mods`]: libraries of others beside the program.
//!
//! [`title`] names the build all addresses are of; [`d3d`] is what every caller of Direct3D shares.
pub mod d3d;
pub mod engine;
pub mod mods;
pub mod panels;
pub mod pc_config;
pub mod render;
pub mod scale;
pub mod scene;
pub mod move_in;
mod session;
pub mod settings;
pub mod start;
pub mod system;
pub mod title;
mod upscaler;
pub mod wide;
