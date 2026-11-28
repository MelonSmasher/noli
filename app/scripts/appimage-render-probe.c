// Observe the actual GTK window, not just JavaScript or a WebKit snapshot:
// the renderer can execute JS successfully while GBM presents no pixels.
#include <webkit2/webkit2.h>

static int result = 1;
static GtkWidget *window;
static WebKitWebView *view;
static unsigned phase;
static gboolean dom_ready;
static guint sample_timer;
static guint8 observed[2][3];

static gboolean fail_timeout(gpointer unused) {
  (void)unused;
  g_printerr("Packaged WebKit did not present its frame (DOM ready=%d; phase=%u; left=%u,%u,%u; right=%u,%u,%u)\n",
    dom_ready, phase, observed[0][0], observed[0][1], observed[0][2],
    observed[1][0], observed[1][1], observed[1][2]);
  gtk_main_quit();
  return G_SOURCE_REMOVE;
}

static gboolean sample_frame(gpointer unused) {
  (void)unused;
  GdkWindow *surface = gtk_widget_get_window(window);
  if (!surface || !gdk_window_is_viewable(surface)) return G_SOURCE_CONTINUE;
  const guint8 expected[2][3] = {{0x24, 0xb6, 0x5a}, {0xe6, 0x9a, 0x27}};
  int width = gdk_window_get_width(surface), height = gdk_window_get_height(surface);
  if (phase && (width < 800 || height < 480)) return G_SOURCE_CONTINUE;
  gboolean matches = TRUE;
  for (int side = 0; side < 2; ++side) {
    GdkPixbuf *pixel = gdk_pixbuf_get_from_window(surface, width * (side ? 3 : 1) / 4, height * 3 / 4, 1, 1);
    if (!pixel) return G_SOURCE_CONTINUE;
    const guint8 *rgb = gdk_pixbuf_read_pixels(pixel);
    for (int channel = 0; channel < 3; ++channel) {
      observed[side][channel] = rgb[channel];
      if (ABS((int)rgb[channel] - expected[side ^ !!phase][channel]) > 4) matches = FALSE;
    }
    g_object_unref(pixel);
  }
  if (!matches) return G_SOURCE_CONTINUE;
  if (!phase) {
    phase = 1;
    gtk_window_resize(GTK_WINDOW(window), 800, 480);
    webkit_web_view_evaluate_javascript(view,
      "document.getElementById('paint').style.flexDirection = 'row-reverse'",
      -1, NULL, NULL, NULL, NULL, NULL);
    return G_SOURCE_CONTINUE;
  }
  result = 0;
  g_print("APPIMAGE_RENDER_OK frames=2 size=%dx%d left=%u,%u,%u right=%u,%u,%u\n",
    width, height, observed[0][0], observed[0][1], observed[0][2],
    observed[1][0], observed[1][1], observed[1][2]);
  sample_timer = 0;
  gtk_main_quit();
  return G_SOURCE_REMOVE;
}

static void title_changed(GObject *object, GParamSpec *spec, gpointer unused) {
  (void)spec; (void)unused;
  if (g_strcmp0(webkit_web_view_get_title(WEBKIT_WEB_VIEW(object)), "RENDER_DOM_READY") || dom_ready) return;
  dom_ready = TRUE;
  sample_timer = g_timeout_add(250, sample_frame, NULL);
}

static void terminated(WebKitWebView *view, WebKitWebProcessTerminationReason reason, gpointer unused) {
  (void)view; (void)unused;
  g_printerr("Packaged WebKit renderer terminated: %d\n", reason);
  gtk_main_quit();
}

static gboolean load_failed(WebKitWebView *view, WebKitLoadEvent event, const char *uri, GError *error, gpointer unused) {
  (void)view; (void)event; (void)uri; (void)unused;
  g_printerr("Packaged WebKit render fixture failed: %s\n", error->message);
  gtk_main_quit();
  return TRUE;
}

int main(int argc, char **argv) {
  gtk_init(&argc, &argv);
  WebKitWebsiteDataManager *manager = webkit_website_data_manager_new_ephemeral();
  WebKitWebContext *context = webkit_web_context_new_with_website_data_manager(manager);
  window = gtk_window_new(GTK_WINDOW_TOPLEVEL);
  gtk_window_set_title(GTK_WINDOW(window), "Noli packaged renderer smoke (disposable)");
  gtk_window_set_default_size(GTK_WINDOW(window), 640, 400);
  view = WEBKIT_WEB_VIEW(webkit_web_view_new_with_context(context));
  gtk_container_add(GTK_CONTAINER(window), GTK_WIDGET(view));
  g_signal_connect(view, "notify::title", G_CALLBACK(title_changed), NULL);
  g_signal_connect(view, "web-process-terminated", G_CALLBACK(terminated), NULL);
  g_signal_connect(view, "load-failed", G_CALLBACK(load_failed), NULL);
  gtk_widget_show_all(window);
  webkit_web_view_load_html(view,
    "<!doctype html><meta charset=utf-8><title>Renderer starting</title>"
    "<style>html,body{margin:0;width:100%;height:100%}#paint{display:flex;"
    "width:100%;height:100%;transform:translate3d(0,0,0);font:28px sans-serif;color:white}"
    "#paint div{width:50%;padding:30px;box-sizing:border-box}</style>"
    "<div id=paint><div style='background:#24b65a'>Packaged WebKit<br>Left green</div>"
    "<div style='background:#e69a27'>Presented frame<br>Right orange</div></div>"
    "<script>requestAnimationFrame(()=>requestAnimationFrame(()=>document.title='RENDER_DOM_READY'))</script>",
    "https://noli-render-probe.invalid/");
  guint deadline = g_timeout_add_seconds(15, fail_timeout, NULL);
  gtk_main();
  if (sample_timer) g_source_remove(sample_timer);
  // The deadline can have removed itself on failure.
  if (g_main_context_find_source_by_id(NULL, deadline)) g_source_remove(deadline);
  gtk_widget_destroy(window);
  g_object_unref(context);
  g_object_unref(manager);
  return result;
}
