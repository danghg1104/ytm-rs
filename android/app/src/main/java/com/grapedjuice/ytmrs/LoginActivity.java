package com.grapedjuice.ytmrs;

import android.annotation.SuppressLint;
import android.app.Activity;
import android.content.Intent;
import android.os.Bundle;
import android.webkit.CookieManager;
import android.webkit.WebSettings;
import android.webkit.WebView;
import android.webkit.WebViewClient;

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

        final String startUrl = SITE_SPOTIFY.equals(site)
                ? "https://accounts.spotify.com/en/login?continue=https%3A%2F%2Fopen.spotify.com%2F"
                : "https://accounts.google.com/ServiceLogin?service=youtube&continue=https%3A%2F%2Fmusic.youtube.com%2F";
        final String homeUrl = SITE_SPOTIFY.equals(site)
                ? "https://open.spotify.com/"
                : "https://music.youtube.com/";

        webView.setWebViewClient(new WebViewClient() {
            @Override
            public void onPageFinished(WebView view, String url) {
                super.onPageFinished(view, url);
                checkCookies(url, homeUrl);
            }
        });

        webView.loadUrl(startUrl);
    }

    private void checkCookies(String url, String homeUrl) {
        if (finished || url == null || !url.startsWith(homeUrl)) {
            return;
        }
        CookieManager cm = CookieManager.getInstance();
        cm.flush();
        String cookies = cm.getCookie(homeUrl);
        if (cookies == null) {
            return;
        }
        if (SITE_SPOTIFY.equals(site)) {
            String spDc = extractCookie(cookies, "sp_dc");
            if (spDc != null && !spDc.isEmpty()) {
                complete(true, spDc);
            }
        } else {
            String ytCookies = cm.getCookie("https://www.youtube.com/");
            String combined = cookies;
            if (ytCookies != null && !ytCookies.isEmpty() && !ytCookies.equals(cookies)) {
                combined = cookies + "; " + ytCookies;
            }
            if (extractCookie(combined, "SAPISID") != null) {
                complete(true, combined);
            }
        }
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
