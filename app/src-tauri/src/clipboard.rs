//! Read the desktop clipboard only in response to a composer paste.
//!
//! GTK clipboard access must happen on the native UI thread, but PNG encoding
//! must not: a 1080p screenshot takes ~95 ms to encode and a 5K one ~640 ms.
//! The UI thread copies the decoded pixels (~2–18 ms) and the blocking pool
//! encodes them. The PNG is returned as raw IPC bytes, not a JSON number
//! array that the renderer would parse on its main thread.

#[tauri::command]
pub async fn clipboard_image(app: tauri::AppHandle) -> Result<tauri::ipc::Response, String> {
    #[cfg(target_os = "linux")]
    {
        let (sender, receiver) = tokio::sync::oneshot::channel();
        app.run_on_main_thread(move || {
            request_pixels(move |pixels| { let _ = sender.send(pixels); });
        }).map_err(|error| error.to_string())?;
        let pixels = tokio::time::timeout(std::time::Duration::from_secs(10), receiver)
            .await
            .map_err(|_| "Clipboard image read timed out.".to_owned())?
            .map_err(|_| "Clipboard image read was interrupted.".to_owned())?;
        let Some(pixels) = pixels else { return Ok(tauri::ipc::Response::new(Vec::new())) };
        let png = tauri::async_runtime::spawn_blocking(move || pixels.encode_png())
            .await
            .map_err(|error| error.to_string())??;
        Ok(tauri::ipc::Response::new(png))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = app;
        Ok(tauri::ipc::Response::new(Vec::new()))
    }
}

/// A decoded clipboard image detached from GTK's UI-thread objects.
#[cfg(target_os = "linux")]
pub struct Pixels {
    bytes: gtk::glib::Bytes,
    has_alpha: bool,
    bits_per_sample: i32,
    width: i32,
    height: i32,
    rowstride: i32,
}

#[cfg(target_os = "linux")]
impl Pixels {
    /// Encodes on the calling thread; call it off the UI thread.
    pub fn encode_png(self) -> Result<Vec<u8>, String> {
        let image = gtk::gdk_pixbuf::Pixbuf::from_bytes(
            &self.bytes,
            gtk::gdk_pixbuf::Colorspace::Rgb,
            self.has_alpha,
            self.bits_per_sample,
            self.width,
            self.height,
            self.rowstride,
        );
        let bytes = image.save_to_bufferv("png", &[]).map_err(|error| error.to_string())?;
        if bytes.len() > 5 * 1024 * 1024 {
            return Err("Clipboard image: images must be 5 MiB or smaller.".to_owned());
        }
        Ok(bytes)
    }
}

/// Reads the clipboard image on the GTK UI thread and hands over its pixels.
#[cfg(target_os = "linux")]
pub fn request_pixels(callback: impl FnOnce(Option<Pixels>) + 'static) {
    // GTK's display backend handles both X11 and Wayland. Never spawn xclip or
    // wl-paste: they may be absent, and bypass the app's display/sandbox context.
    let clipboard = gtk::Clipboard::get(&gtk::gdk::SELECTION_CLIPBOARD);
    clipboard.request_image(move |_, image| {
        callback(image.map(|image| Pixels {
            bytes: image.read_pixel_bytes(),
            has_alpha: image.has_alpha(),
            bits_per_sample: image.bits_per_sample(),
            width: image.width(),
            height: image.height(),
            rowstride: image.rowstride(),
        }));
    });
}
