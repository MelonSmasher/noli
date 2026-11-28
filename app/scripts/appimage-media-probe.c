// Run through the extracted AppImage launcher so WebKit, GStreamer and plugins
// come from the distributable. No Noli state, server or real broadcaster needed.
#include <webkit2/webkit2.h>

static int result = 1;
static gboolean timeout(gpointer unused) {
  (void)unused;
  g_printerr("Packaged WebKit playback timed out\n");
  gtk_main_quit();
  return G_SOURCE_REMOVE;
}
static void terminated(WebKitWebView *view, WebKitWebProcessTerminationReason reason, gpointer unused) {
  (void)view; (void)unused;
  g_printerr("Packaged WebKit renderer terminated: %d\n", reason);
  gtk_main_quit();
}
static void title_changed(GObject *object, GParamSpec *spec, gpointer unused) {
  (void)spec; (void)unused;
  const char *title = webkit_web_view_get_title(WEBKIT_WEB_VIEW(object));
  if (g_strcmp0(title, "media-passed") == 0) {
    result = 0;
    g_print("Packaged WebKit audio playback passed\n");
    gtk_main_quit();
  } else if (title && g_str_has_prefix(title, "media-failed")) {
    g_printerr("Packaged WebKit audio failed to play: %s\n", title);
    gtk_main_quit();
  }
}
int main(int argc, char **argv) {
  if (argc != 2) return 2;
  gtk_init(&argc, &argv);
  GtkWidget *window = gtk_window_new(GTK_WINDOW_TOPLEVEL);
  WebKitWebsitePolicies *policies = webkit_website_policies_new_with_policies("autoplay", WEBKIT_AUTOPLAY_ALLOW, NULL);
  WebKitWebView *view = WEBKIT_WEB_VIEW(g_object_new(WEBKIT_TYPE_WEB_VIEW, "website-policies", policies, NULL));
  g_object_unref(policies);
  WebKitSettings *settings = webkit_web_view_get_settings(view);
  webkit_settings_set_media_playback_requires_user_gesture(settings, FALSE);
  g_signal_connect(view, "notify::title", G_CALLBACK(title_changed), NULL);
  g_signal_connect(view, "web-process-terminated", G_CALLBACK(terminated), NULL);
  gtk_container_add(GTK_CONTAINER(window), GTK_WIDGET(view));
  gtk_widget_show_all(window);
  webkit_web_view_load_uri(view, argv[1]);
  g_timeout_add_seconds(25, timeout, NULL);
  gtk_main();
  gtk_widget_destroy(window);
  return result;
}
