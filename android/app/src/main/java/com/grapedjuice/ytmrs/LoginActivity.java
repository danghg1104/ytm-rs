package com.grapedjuice.ytmrs;

import android.annotation.SuppressLint;
import android.app.Activity;
import android.content.Intent;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.webkit.CookieManager;
import android.webkit.WebResourceRequest;
import android.webkit.WebSettings;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import android.window.OnBackInvokedDispatcher;

public class LoginActivity extends Activity {
    static {
        System.loadLibrary("ytm_rs");
    }

    public static final String EXTRA_SITE = "site";
    private static final String SITE_GOOGLE = "google";
    private static final String SITE_SPOTIFY = "spotify";

    private static native void nativeOnLoginDone(boolean ok, String cookieOrError);

    private WebView webView;
    private String site = SITE_GOOGLE;
    private boolean finished = false;

    public static void launch(Activity parent, String site) {
        Intent intent = new Intent(parent, LoginActivity.class);
        intent.putExtra(EXTRA_SITE, site);
        parent.startActivity(intent);
    }

    public static void forgetAll() {
        CookieManager cm = CookieManager.getInstance();
        cm.removeAllCookies(null);
        cm.flush();
    }

    @SuppressLint("SetJavaScriptEnabled")
    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        String extra = getIntent() != null ? getIntent().getStringExtra(EXTRA_SITE) : null;
        if (extra != null) {
            site = extra;
        }

        webView = new WebView(this);
        setContentView(webView);

        CookieManager cm = CookieManager.getInstance();
        cm.setAcceptCookie(true);
        cm.setAcceptThirdPartyCookies(webView, true);

        WebSettings settings = webView.getSettings();
        settings.setJavaScriptEnabled(true);
        settings.setDomStorageEnabled(true);
        settings.setDatabaseEnabled(true);
        settings.setAllowFileAccess(false);
        settings.setAllowContentAccess(false);
        settings.setMixedContentMode(WebSettings.MIXED_CONTENT_NEVER_ALLOW);
        settings.setSupportMultipleWindows(false);
        String ua = settings.getUserAgentString();
        if (ua != null && ua.contains("; wv)")) {
            settings.setUserAgentString(ua.replace("; wv)", ")"));
        }

        final String startUrl = SITE_SPOTIFY.equals(site)
                ? "https://accounts.spotify.com/en/login?continue=https%3A%2F%2Fopen.spotify.com%2F"
                : "https://accounts.google.com/ServiceLogin?service=youtube&continue=https%3A%2F%2Fmusic.youtube.com%2F";
        final String homeUrl = SITE_SPOTIFY.equals(site)
                ? "https://open.spotify.com/"
                : "https://music.youtube.com/";

        webView.setWebViewClient(new WebViewClient() {
            @Override
            public boolean shouldOverrideUrlLoading(WebView view, WebResourceRequest request) {
                Uri uri = request != null ? request.getUrl() : null;
                if (uri == null) {
                    return false;
                }
                String scheme = uri.getScheme();
                if (!"https".equalsIgnoreCase(scheme)) {
                    return true;
                }
                return false;
            }

            @Override
            public void onPageFinished(WebView view, String url) {
                super.onPageFinished(view, url);
                checkCookies(url, homeUrl);
            }
        });

        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            getOnBackInvokedDispatcher().registerOnBackInvokedCallback(
                    OnBackInvokedDispatcher.PRIORITY_DEFAULT,
                    this::handleBackNavigation
            );
        }

        webView.loadUrl(startUrl);
    }

    @SuppressWarnings("deprecation")
    @Override
    public void onBackPressed() {
        handleBackNavigation();
    }

    private void handleBackNavigation() {
        if (webView != null && webView.canGoBack()) {
            webView.goBack();
        } else {
            finish();
        }
    }

    private static boolean isPostLoginYouTubeUrl(String url) {
        if (url == null) {
            return false;
        }
        Uri uri = Uri.parse(url);
        String host = uri.getHost();
        if (host == null) {
            return false;
        }
        return "music.youtube.com".equalsIgnoreCase(host)
                || "www.youtube.com".equalsIgnoreCase(host)
                || "m.youtube.com".equalsIgnoreCase(host);
    }

    private void checkCookies(String url, String homeUrl) {
        if (finished || url == null) {
            return;
        }
        CookieManager cm = CookieManager.getInstance();
        cm.flush();
        if (SITE_SPOTIFY.equals(site)) {
            if (!url.startsWith(homeUrl)) {
                return;
            }
            String cookies = cm.getCookie(homeUrl);
            if (cookies == null) {
                return;
            }
            String spDc = extractCookie(cookies, "sp_dc");
            if (spDc != null && !spDc.trim().isEmpty()) {
                complete(true, spDc);
            }
            return;
        }

        if (!isPostLoginYouTubeUrl(url)) {
            return;
        }
        String musicCookies = cm.getCookie("https://music.youtube.com/");
        String ytCookies = cm.getCookie("https://www.youtube.com/");
        String combined = combineCookies(musicCookies, ytCookies);
        if (combined.isEmpty()) {
            return;
        }
        if (hasNonEmptyCookie(combined, "SAPISID") || hasNonEmptyCookie(combined, "__Secure-1PAPISID")) {
            complete(true, combined);
        }
    }

    private static String combineCookies(String primary, String secondary) {
        if (primary == null || primary.isEmpty()) {
            return secondary != null ? secondary : "";
        }
        if (secondary == null || secondary.isEmpty() || secondary.equals(primary)) {
            return primary;
        }
        return primary + "; " + secondary;
    }

    private static boolean hasNonEmptyCookie(String header, String name) {
        String val = extractCookie(header, name);
        return val != null && !val.trim().isEmpty();
    }

    private static String extractCookie(String header, String name) {
        String prefix = name + "=";
        for (String part : header.split(";")) {
            String trimmed = part.trim();
            if (trimmed.startsWith(prefix)) {
                return trimmed.substring(prefix.length());
            }
        }
        return null;
    }

    private void complete(boolean ok, String value) {
        if (finished) {
            return;
        }
        finished = true;
        try {
            nativeOnLoginDone(ok, value);
        } catch (UnsatisfiedLinkError ignored) {
        }
        finish();
    }

    @Override
    protected void onDestroy() {
        if (!finished) {
            finished = true;
            try {
                nativeOnLoginDone(false, "");
            } catch (UnsatisfiedLinkError ignored) {
            }
        }
        if (webView != null) {
            webView.destroy();
            webView = null;
        }
        super.onDestroy();
    }
}
