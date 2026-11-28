#include <webkit2/webkit2.h>
#include <string.h>

static int result = 1;
static char *script;

static gboolean deadline(gpointer unused) {
  (void)unused;
  g_printerr("IDB_FAIL native deadline exceeded\n");
  gtk_main_quit();
  return G_SOURCE_CONTINUE;
}

static void uri(WebKitURISchemeRequest *request, gpointer unused) {
  (void)unused;
  if (strcmp(webkit_uri_scheme_request_get_uri(request), "tauri://localhost/") != 0) {
    GError *error = g_error_new_literal(G_IO_ERROR, G_IO_ERROR_PERMISSION_DENIED, "Unexpected probe resource");
    webkit_uri_scheme_request_finish_error(request, error);
    g_error_free(error);
    return;
  }
  char *html = g_strdup_printf("<!doctype html><meta charset=\"utf-8\"><title>Storage probe</title><script>%s</script>", script);
  gsize size = strlen(html);
  GInputStream *stream = g_memory_input_stream_new_from_data(html, size, g_free);
  webkit_uri_scheme_request_finish(request, stream, size, "text/html");
  g_object_unref(stream);
}

static void title_changed(GObject *object, GParamSpec *spec, gpointer unused) {
  (void)spec; (void)unused;
  const char *title = webkit_web_view_get_title(WEBKIT_WEB_VIEW(object));
  if (title && (g_str_has_prefix(title, "IDB_OK ") || g_str_has_prefix(title, "IDB_FAIL "))) {
    result = g_str_has_prefix(title, "IDB_OK ") ? 0 : 1;
    g_print("%s\n", title);
    gtk_main_quit();
  }
}

static void terminated(WebKitWebView *view, WebKitWebProcessTerminationReason reason, gpointer unused) {
  (void)view; (void)unused;
  result = 1;
  g_printerr("IDB_FAIL WebKit child terminated: %d\n", reason);
  gtk_main_quit();
}

static gboolean load_failed(WebKitWebView *view, WebKitLoadEvent event, const char *uri_value, GError *error, gpointer unused) {
  (void)view; (void)event; (void)uri_value; (void)unused;
  result = 1;
  g_printerr("IDB_FAIL page load: %s\n", error->message);
  gtk_main_quit();
  return TRUE;
}

int main(int argc, char **argv) {
  gtk_init(&argc, &argv);
  if (argc != 3) { g_printerr("Usage: storage-probe PROFILE SCRIPT\n"); return 2; }
  GError *error = NULL;
  if (!g_file_get_contents(argv[2], &script, NULL, &error)) {
    g_printerr("IDB_FAIL script: %s\n", error->message);
    g_error_free(error);
    return 2;
  }
  char *cache = g_build_filename(argv[1], "probe-cache", NULL);
  WebKitWebsiteDataManager *manager = webkit_website_data_manager_new("base-data-directory", argv[1], "base-cache-directory", cache, NULL);
  WebKitWebContext *context = webkit_web_context_new_with_website_data_manager(manager);
  WebKitSecurityManager *security = webkit_web_context_get_security_manager(context);
  webkit_security_manager_register_uri_scheme_as_secure(security, "tauri");
  webkit_security_manager_register_uri_scheme_as_local(security, "tauri");
  webkit_security_manager_register_uri_scheme_as_cors_enabled(security, "tauri");
  webkit_web_context_register_uri_scheme(context, "tauri", uri, NULL, NULL);
  WebKitWebView *view = WEBKIT_WEB_VIEW(webkit_web_view_new_with_context(context));
  GtkWidget *window = gtk_window_new(GTK_WINDOW_TOPLEVEL);
  gtk_window_set_title(GTK_WINDOW(window), "Private Noli storage compatibility probe");
  gtk_container_add(GTK_CONTAINER(window), GTK_WIDGET(view));
  g_signal_connect(view, "notify::title", G_CALLBACK(title_changed), NULL);
  g_signal_connect(view, "web-process-terminated", G_CALLBACK(terminated), NULL);
  g_signal_connect(view, "load-failed", G_CALLBACK(load_failed), NULL);
  g_print("WEBKIT %u.%u.%u\n", webkit_get_major_version(), webkit_get_minor_version(), webkit_get_micro_version());
  gtk_widget_show_all(window);
  guint timer = g_timeout_add_seconds(45, deadline, NULL);
  webkit_web_view_load_uri(view, "tauri://localhost/");
  gtk_main();
  g_source_remove(timer);
  gtk_widget_destroy(window);
  g_object_unref(context);
  g_object_unref(manager);
  g_free(cache);
  g_free(script);
  return result;
}
