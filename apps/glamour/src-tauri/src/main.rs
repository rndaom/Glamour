// Prevents additional console window on Windows in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(target_os = "linux")]
fn configure_linux_webkit_env() {
    // WebKitGTK 2.42+ defaults to its DMABUF compositor, which frequently renders a
    // solid blank window (or leaks VRAM / drops surfaces after GPU resets) on Linux
    // Wayland compositors (Hyprland/wlroots) and AMD RDNA4 / NVIDIA drivers.
    // Disable DMABUF rendering by default unless the user explicitly configured it.
    if std::env::var_os("WEBKIT_DISABLE_DMABUF_RENDERER").is_none() {
        // SAFETY: Called at the very start of `main()` while single-threaded,
        // before GTK, WebKitGTK, or Tokio spawns any threads.
        unsafe {
            std::env::set_var("WEBKIT_DISABLE_DMABUF_RENDERER", "1");
        }
    }

    // When spawned from Steam's Deadlock launch wrapper (`--steam-session`), strip
    // leaked Steam graphics/shader-cache/overlay variables so WebKitGTK/Mesa never
    // shares Deadlock's Fossilize/Mesa shader cache or loads Steam Vulkan layers.
    const STEAM_GFX_ENV_VARS: &[&str] = &[
        "ENABLE_VK_LAYER_VALVE_steam_overlay_1",
        "ENABLE_VK_LAYER_VALVE_steam_fossilize_1",
        "MESA_DISK_CACHE_READ_ONLY_FOZ_DBS",
        "MESA_DISK_CACHE_SINGLE_FILE",
        "MESA_GLSL_CACHE_DIR",
        "MESA_SHADER_CACHE_DIR",
        "AMD_VK_PIPELINE_CACHE_PATH",
        "AMD_VK_PIPELINE_CACHE_FILENAME",
        "AMD_VK_USE_PIPELINE_CACHE",
        "SteamOverlayGameId",
    ];
    for key in STEAM_GFX_ENV_VARS {
        if std::env::var_os(key).is_some() {
            // SAFETY: Single-threaded process startup before any threads exist.
            unsafe {
                std::env::remove_var(key);
            }
        }
    }
}

fn main() {
    #[cfg(target_os = "linux")]
    configure_linux_webkit_env();

    glamour_lib::run()
}
