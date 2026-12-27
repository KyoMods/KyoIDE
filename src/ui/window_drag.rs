use gpui::Window;

/// Initiates an interactive OS window move from a custom client-side titlebar drag region.
pub fn start_window_drag(window: &Window) {
    window.start_window_move();
}
