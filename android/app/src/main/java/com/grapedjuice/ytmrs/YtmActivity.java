package com.grapedjuice.ytmrs;

import android.Manifest;
import android.app.Activity;
import android.app.NativeActivity;
import android.content.BroadcastReceiver;
import android.content.ClipData;
import android.content.ContentResolver;
import android.content.ContentValues;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.content.pm.PackageManager;
import android.database.Cursor;
import android.graphics.drawable.ColorDrawable;
import android.net.ConnectivityManager;
import android.net.Network;
import android.net.NetworkCapabilities;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.os.Environment;
import android.os.PowerManager;
import android.provider.MediaStore;
import android.provider.OpenableColumns;
import android.security.keystore.KeyGenParameterSpec;
import android.security.keystore.KeyProperties;
import android.text.Editable;
import android.text.InputType;
import android.text.TextUtils;
import android.text.TextWatcher;
import android.util.Log;
import android.view.KeyEvent;
import android.view.MotionEvent;
import android.view.View;
import android.view.ViewGroup;
import android.view.WindowInsets;
import android.view.WindowInsetsController;
import android.view.WindowManager;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.InputConnection;
import android.view.inputmethod.InputConnectionWrapper;
import android.view.inputmethod.InputMethodManager;
import android.widget.EditText;
import android.window.OnBackInvokedDispatcher;

import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.InputStream;
import java.io.OutputStream;
import java.security.KeyStore;
import java.util.ArrayList;

import javax.crypto.Cipher;
import javax.crypto.KeyGenerator;
import javax.crypto.SecretKey;
import javax.crypto.spec.GCMParameterSpec;

public class YtmActivity extends NativeActivity {
    static {
        System.loadLibrary("ytm_rs");
    }

    private static final int KEY_BACKSPACE = 1;
    private static final int KEY_ENTER = 2;
    private static final int KEY_TAB = 3;
    private static final int KEY_ESCAPE = 4;
    private static final int REQ_OPEN_DOC = 2001;
    private static final int REQ_SAVE_DOC = 2002;

    private static native void nativeOnImeText(String text);
    private static native void nativeOnImeKey(int keyCode);
    private static native void nativeOnImeHeight(int bottomPx);
    private static native boolean nativeOnBack();
    private static native void nativeOnFilesPicked(int kind, String joinedPaths);
    private static native void nativeOnSaveDone(int kind, boolean ok, String label);
    private static native void nativeOnDeepLink(String url);
    private static native void nativeOnEnvironmentState(boolean metered, boolean powerSave);

    private EditText bridgeView;
    private boolean suppressWatcher = false;
    private String prevText = "";
    private int lastImeBottom = -1;
    private ConnectivityManager.NetworkCallback networkCallback;
    private BroadcastReceiver powerSaveReceiver;
    private static final int EXPORT_WRITTEN = 0;
    private static final int EXPORT_EXISTS = 1;
    private static final int EXPORT_FAILED = 2;
    private static volatile int pendingPickKind = 0;
    private static volatile int pendingSaveKind = 0;
    private static volatile String pendingSavePath = null;
    private static final String VAULT_KEY_ALIAS = "ytm_vault_aes_v1";
    private static final Object VAULT_LOCK = new Object();

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        getWindow().setBackgroundDrawable(new ColorDrawable(0xFF0C0C0C));
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
            WindowManager.LayoutParams lp = getWindow().getAttributes();
            lp.layoutInDisplayCutoutMode = WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_NEVER;
            getWindow().setAttributes(lp);
        }
        enableImmersiveFullscreen();

        bridgeView = new EditText(this) {
            @Override
            public boolean onTouchEvent(MotionEvent event) {
                return false;
            }

            @Override
            public InputConnection onCreateInputConnection(EditorInfo outAttrs) {
                InputConnection base = super.onCreateInputConnection(outAttrs);
                if (base == null) {
                    return null;
                }
                return new InputConnectionWrapper(base, true) {
                    @Override
                    public boolean deleteSurroundingText(int beforeLength, int afterLength) {
                        if (prevText.isEmpty() && beforeLength > 0) {
                            for (int i = 0; i < beforeLength; i++) {
                                safeKey(KEY_BACKSPACE);
                            }
                            return true;
                        }
                        return super.deleteSurroundingText(beforeLength, afterLength);
                    }

                    @Override
                    public boolean deleteSurroundingTextInCodePoints(int beforeLength, int afterLength) {
                        if (prevText.isEmpty() && beforeLength > 0) {
                            for (int i = 0; i < beforeLength; i++) {
                                safeKey(KEY_BACKSPACE);
                            }
                            return true;
                        }
                        return super.deleteSurroundingTextInCodePoints(beforeLength, afterLength);
                    }

                    @Override
                    public boolean sendKeyEvent(KeyEvent event) {
                        if (event.getAction() == KeyEvent.ACTION_DOWN
                                && event.getKeyCode() == KeyEvent.KEYCODE_DEL
                                && prevText.isEmpty()) {
                            safeKey(KEY_BACKSPACE);
                            return true;
                        }
                        return super.sendKeyEvent(event);
                    }
                };
            }
        };
        bridgeView.setAlpha(0f);
        bridgeView.setBackground(null);
        bridgeView.setCursorVisible(false);
        bridgeView.setSingleLine(true);
        bridgeView.setFocusable(true);
        bridgeView.setFocusableInTouchMode(true);
        bridgeView.setInputType(InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_NORMAL);
        bridgeView.setImeOptions(
                EditorInfo.IME_ACTION_SEARCH
                        | EditorInfo.IME_FLAG_NO_EXTRACT_UI
                        | EditorInfo.IME_FLAG_NO_FULLSCREEN
        );

        bridgeView.addTextChangedListener(new TextWatcher() {
            @Override
            public void beforeTextChanged(CharSequence s, int start, int count, int after) {
            }

            @Override
            public void onTextChanged(CharSequence s, int start, int before, int count) {
            }

            @Override
            public void afterTextChanged(Editable s) {
                if (suppressWatcher) {
                    return;
                }
                String next = s != null ? s.toString() : "";
                dispatchDiff(prevText, next);
                prevText = next;
            }
        });

        bridgeView.setOnEditorActionListener((v, actionId, event) -> {
            if (actionId == EditorInfo.IME_ACTION_SEARCH
                    || actionId == EditorInfo.IME_ACTION_DONE
                    || actionId == EditorInfo.IME_ACTION_GO
                    || actionId == EditorInfo.IME_ACTION_SEND
                    || (event != null && event.getKeyCode() == KeyEvent.KEYCODE_ENTER && event.getAction() == KeyEvent.ACTION_DOWN)) {
                safeKey(KEY_ENTER);
                setSoftInput(this, false, false);
                return true;
            }
            return false;
        });

        bridgeView.setOnKeyListener((v, keyCode, event) -> {
            if (event.getAction() == KeyEvent.ACTION_DOWN) {
                if (keyCode == KeyEvent.KEYCODE_DEL && prevText.isEmpty()) {
                    safeKey(KEY_BACKSPACE);
                    return true;
                } else if (keyCode == KeyEvent.KEYCODE_ENTER || keyCode == KeyEvent.KEYCODE_NUMPAD_ENTER) {
                    safeKey(KEY_ENTER);
                    setSoftInput(this, false, false);
                    return true;
                } else if (keyCode == KeyEvent.KEYCODE_TAB) {
                    safeKey(KEY_TAB);
                    return true;
                } else if (keyCode == KeyEvent.KEYCODE_ESCAPE) {
                    safeKey(KEY_ESCAPE);
                    return true;
                }
            }
            return false;
        });

        addContentView(bridgeView, new ViewGroup.LayoutParams(1, 1));

        getWindow().getDecorView().setOnApplyWindowInsetsListener((v, insets) -> {
            int imeBottom;
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                imeBottom = insets.getInsets(WindowInsets.Type.ime()).bottom;
            } else {
                imeBottom = Math.max(0, insets.getSystemWindowInsetBottom() - insets.getStableInsetBottom());
            }
            if (imeBottom != lastImeBottom) {
                lastImeBottom = imeBottom;
                Log.i("YtmIme", "insets imeBottom=" + imeBottom);
                safeImeHeight(imeBottom);
            }
            return v.onApplyWindowInsets(insets);
        });

        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            if (checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED) {
                requestPermissions(new String[]{Manifest.permission.POST_NOTIFICATIONS}, 101);
            }
            getOnBackInvokedDispatcher().registerOnBackInvokedCallback(
                    OnBackInvokedDispatcher.PRIORITY_DEFAULT,
                    this::handleBackAction
            );
        }

        handleDeepLinkIntent(getIntent());
        registerEnvironmentObservers();
    }

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        setIntent(intent);
        handleDeepLinkIntent(intent);
    }

    @Override
    protected void onResume() {
        super.onResume();
        pushEnvironmentState();
    }

    @Override
    protected void onDestroy() {
        if (networkCallback != null) {
            try {
                ConnectivityManager cm = (ConnectivityManager) getSystemService(Context.CONNECTIVITY_SERVICE);
                if (cm != null) {
                    cm.unregisterNetworkCallback(networkCallback);
                }
            } catch (Exception ignored) {
            }
            networkCallback = null;
        }
        if (powerSaveReceiver != null) {
            try {
                unregisterReceiver(powerSaveReceiver);
            } catch (Exception ignored) {
            }
            powerSaveReceiver = null;
        }
        super.onDestroy();
    }

    private void handleDeepLinkIntent(Intent intent) {
        if (intent == null || (intent.getFlags() & Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY) != 0) {
            return;
        }
        if (Intent.ACTION_VIEW.equals(intent.getAction())) {
            String url = intent.getDataString();
            if (url != null && !url.isEmpty()) {
                safeDeepLink(url);
                intent.setData(null);
            }
        }
    }

    private void registerEnvironmentObservers() {
        try {
            ConnectivityManager cm = (ConnectivityManager) getSystemService(Context.CONNECTIVITY_SERVICE);
            if (cm != null) {
                networkCallback = new ConnectivityManager.NetworkCallback() {
                    @Override
                    public void onAvailable(Network network) {
                        pushEnvironmentState();
                    }

                    @Override
                    public void onLost(Network network) {
                        pushEnvironmentState();
                    }

                    @Override
                    public void onCapabilitiesChanged(Network network, NetworkCapabilities caps) {
                        pushEnvironmentState();
                    }
                };
                cm.registerDefaultNetworkCallback(networkCallback);
            }
        } catch (Exception e) {
            Log.w("YtmEnv", "NetworkCallback registration failed", e);
        }
        try {
            powerSaveReceiver = new BroadcastReceiver() {
                @Override
                public void onReceive(Context context, Intent intent) {
                    pushEnvironmentState();
                }
            };
            IntentFilter filter = new IntentFilter(PowerManager.ACTION_POWER_SAVE_MODE_CHANGED);
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                registerReceiver(powerSaveReceiver, filter, Context.RECEIVER_NOT_EXPORTED);
            } else {
                registerReceiver(powerSaveReceiver, filter);
            }
        } catch (Exception e) {
            Log.w("YtmEnv", "PowerSave receiver registration failed", e);
        }
        pushEnvironmentState();
    }

    private void pushEnvironmentState() {
        boolean metered = false;
        boolean powerSave = false;
        try {
            ConnectivityManager cm = (ConnectivityManager) getSystemService(Context.CONNECTIVITY_SERVICE);
            if (cm != null) {
                metered = cm.isActiveNetworkMetered();
            }
        } catch (Exception ignored) {
        }
        try {
            PowerManager pm = (PowerManager) getSystemService(Context.POWER_SERVICE);
            if (pm != null) {
                powerSave = pm.isPowerSaveMode();
            }
        } catch (Exception ignored) {
        }
        safeEnvironmentState(metered, powerSave);
    }

    @SuppressWarnings("deprecation")
    @Override
    public void onBackPressed() {
        handleBackAction();
    }

    private void handleBackAction() {
        boolean handled = false;
        try {
            handled = nativeOnBack();
        } catch (UnsatisfiedLinkError ignored) {
        }
        if (!handled) {
            moveTaskToBack(true);
        }
    }

    @Override
    public void onWindowFocusChanged(boolean hasFocus) {
        super.onWindowFocusChanged(hasFocus);
        if (hasFocus) {
            enableImmersiveFullscreen();
        }
    }

    @SuppressWarnings("deprecation")
    private void enableImmersiveFullscreen() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            getWindow().setDecorFitsSystemWindows(false);
            WindowInsetsController controller = getWindow().getInsetsController();
            if (controller != null) {
                controller.hide(WindowInsets.Type.statusBars() | WindowInsets.Type.navigationBars());
                controller.setSystemBarsBehavior(WindowInsetsController.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE);
            }
        } else {
            getWindow().getDecorView().setSystemUiVisibility(
                    View.SYSTEM_UI_FLAG_IMMERSIVE_STICKY
                            | View.SYSTEM_UI_FLAG_FULLSCREEN
                            | View.SYSTEM_UI_FLAG_HIDE_NAVIGATION
                            | View.SYSTEM_UI_FLAG_LAYOUT_STABLE
                            | View.SYSTEM_UI_FLAG_LAYOUT_FULLSCREEN
                            | View.SYSTEM_UI_FLAG_LAYOUT_HIDE_NAVIGATION
            );
        }
    }

    private void dispatchDiff(String oldStr, String newStr) {
        int minLen = Math.min(oldStr.length(), newStr.length());
        int prefixUtf16 = 0;
        while (prefixUtf16 < minLen) {
            int cp1 = oldStr.codePointAt(prefixUtf16);
            int cp2 = newStr.codePointAt(prefixUtf16);
            if (cp1 != cp2) {
                break;
            }
            prefixUtf16 += Character.charCount(cp1);
        }
        int deleteChars = oldStr.codePointCount(prefixUtf16, oldStr.length());
        for (int i = 0; i < deleteChars; i++) {
            safeKey(KEY_BACKSPACE);
        }
        String insert = newStr.substring(prefixUtf16);
        if (!insert.isEmpty()) {
            if ("\n".equals(insert) || "\r\n".equals(insert)) {
                safeKey(KEY_ENTER);
            } else {
                safeText(insert);
            }
        }
    }

    public static void setSoftInput(Activity activity, boolean show, boolean clearBuffer) {
        if (!(activity instanceof YtmActivity)) {
            return;
        }
        YtmActivity ytm = (YtmActivity) activity;
        ytm.runOnUiThread(() -> {
            if (ytm.bridgeView == null) {
                return;
            }
            InputMethodManager imm = (InputMethodManager) ytm.getSystemService(Context.INPUT_METHOD_SERVICE);
            if (imm == null) {
                return;
            }
            Log.i("YtmIme", "setSoftInput show=" + show + " clear=" + clearBuffer);
            if (show) {
                if (clearBuffer) {
                    ytm.suppressWatcher = true;
                    ytm.bridgeView.setText("");
                    ytm.prevText = "";
                    ytm.suppressWatcher = false;
                }
                ytm.bridgeView.requestFocus();
                if (clearBuffer) {
                    imm.restartInput(ytm.bridgeView);
                }
                if (!imm.showSoftInput(ytm.bridgeView, InputMethodManager.SHOW_IMPLICIT)) {
                    ytm.bridgeView.postDelayed(() -> {
                        ytm.bridgeView.requestFocus();
                        imm.showSoftInput(ytm.bridgeView, InputMethodManager.SHOW_IMPLICIT);
                    }, 60);
                }
            } else {
                imm.hideSoftInputFromWindow(ytm.bridgeView.getWindowToken(), 0);
                ytm.enableImmersiveFullscreen();
            }
        });
    }

    public static boolean openUrl(Activity activity, String url) {
        if (activity == null || url == null || url.isEmpty()) {
            return false;
        }
        try {
            Intent intent = new Intent(Intent.ACTION_VIEW, Uri.parse(url));
            intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
            activity.startActivity(intent);
            return true;
        } catch (Exception ignored) {
            return false;
        }
    }

    public static void setKeepScreenOn(Activity activity, boolean on) {
        if (activity == null) {
            return;
        }
        activity.runOnUiThread(() -> {
            if (on) {
                activity.getWindow().addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
            } else {
                activity.getWindow().clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
            }
        });
    }

    public static void restartApp(Activity activity) {
        if (activity == null) {
            return;
        }
        activity.runOnUiThread(() -> {
            Intent launch = activity.getPackageManager().getLaunchIntentForPackage(activity.getPackageName());
            if (launch != null) {
                launch.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK | Intent.FLAG_ACTIVITY_CLEAR_TASK);
                activity.startActivity(launch);
            }
            activity.finishAndRemoveTask();
            Runtime.getRuntime().exit(0);
        });
    }

    public static void pickFiles(Activity activity, int kind, boolean multiple, String mime) {
        if (activity == null) {
            safeFilesPicked(kind, "");
            return;
        }
        activity.runOnUiThread(() -> {
            try {
                pendingPickKind = kind;
                Intent intent = new Intent(Intent.ACTION_OPEN_DOCUMENT);
                intent.addCategory(Intent.CATEGORY_OPENABLE);
                intent.setType(mime != null && !mime.isEmpty() ? mime : "*/*");
                intent.putExtra(Intent.EXTRA_ALLOW_MULTIPLE, multiple);
                activity.startActivityForResult(intent, REQ_OPEN_DOC);
            } catch (Exception ignored) {
                pendingPickKind = 0;
                safeFilesPicked(kind, "");
            }
        });
    }

    public static void saveDocument(Activity activity, int kind, String mime, String fileName, String srcPath) {
        if (activity == null || srcPath == null || srcPath.isEmpty()) {
            safeSaveDone(kind, false, "");
            return;
        }
        activity.runOnUiThread(() -> {
            try {
                pendingSaveKind = kind;
                pendingSavePath = srcPath;
                Intent intent = new Intent(Intent.ACTION_CREATE_DOCUMENT);
                intent.addCategory(Intent.CATEGORY_OPENABLE);
                intent.setType(mime != null && !mime.isEmpty() ? mime : "application/octet-stream");
                intent.putExtra(Intent.EXTRA_TITLE, fileName != null ? fileName : "export");
                activity.startActivityForResult(intent, REQ_SAVE_DOC);
            } catch (Exception ignored) {
                pendingSaveKind = 0;
                pendingSavePath = null;
                safeSaveDone(kind, false, "");
            }
        });
    }

    public static void exportAudio(Activity activity, String mime, String fileName, String srcPath) {
        if (activity == null || fileName == null || fileName.isEmpty() || srcPath == null || srcPath.isEmpty()) {
            safeSaveDone(2, false, "");
            return;
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            new Thread(() -> {
                int outcome = writeMediaStoreAudio(activity.getContentResolver(), mime, fileName, srcPath);
                boolean ok = outcome != EXPORT_FAILED;
                safeSaveDone(2, ok, ok ? ("Music/Dan Music/" + fileName) : "");
            }).start();
            return;
        }
        // Pre-Android 10 fallback: copy to cache first so REQ_SAVE_DOC deleting the source leaves offline file intact.
        new Thread(() -> {
            File src = new File(srcPath);
            String safeName = fileName.replaceAll("[\\r\\n/\\\\:]", "_");
            File tmp = new File(activity.getCacheDir(), "export_" + System.currentTimeMillis() + "_" + safeName);
            try (InputStream in = new FileInputStream(src);
                 OutputStream os = new FileOutputStream(tmp)) {
                byte[] buf = new byte[16384];
                int n;
                while ((n = in.read(buf)) > 0) {
                    os.write(buf, 0, n);
                }
                os.flush();
                saveDocument(activity, 2, mime, fileName, tmp.getAbsolutePath());
            } catch (Exception ignored) {
                tmp.delete();
                safeSaveDone(2, false, "");
            }
        }).start();
    }

    public static void exportAllAudio(Activity activity, String batchSpec) {
        if (activity == null || batchSpec == null || batchSpec.isEmpty()) {
            safeSaveDone(3, false, "");
            return;
        }
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) {
            safeSaveDone(3, false, "");
            return;
        }
        new Thread(() -> {
            String[] lines = batchSpec.split("\n");
            int total = 0;
            int done = 0;
            ContentResolver resolver = activity.getContentResolver();
            for (String line : lines) {
                if (line.isEmpty()) {
                    continue;
                }
                String[] parts = line.split("\t", 3);
                if (parts.length < 3) {
                    continue;
                }
                total++;
                int outcome = writeMediaStoreAudio(resolver, parts[0], parts[1], parts[2]);
                if (outcome != EXPORT_FAILED) {
                    done++;
                }
            }
            boolean ok = total > 0 && done > 0;
            safeSaveDone(3, ok, ok ? ("Music/Dan Music (" + done + "/" + total + ")") : "");
        }).start();
    }

    private static int writeMediaStoreAudio(ContentResolver resolver, String mime, String fileName, String srcPath) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) {
            return EXPORT_FAILED;
        }
        String relPath = Environment.DIRECTORY_MUSIC + "/Dan Music";
        try (Cursor c = resolver.query(
                MediaStore.Audio.Media.EXTERNAL_CONTENT_URI,
                new String[]{MediaStore.MediaColumns._ID},
                MediaStore.MediaColumns.DISPLAY_NAME + "=? AND " + MediaStore.MediaColumns.RELATIVE_PATH + " LIKE ?",
                new String[]{fileName, relPath + "%"},
                null)) {
            if (c != null && c.moveToFirst()) {
                return EXPORT_EXISTS;
            }
        } catch (Exception ignored) {
        }
        ContentValues values = new ContentValues();
        values.put(MediaStore.MediaColumns.DISPLAY_NAME, fileName);
        values.put(MediaStore.MediaColumns.MIME_TYPE, mime != null && !mime.isEmpty() ? mime : "audio/*");
        values.put(MediaStore.MediaColumns.RELATIVE_PATH, relPath);
        values.put(MediaStore.MediaColumns.IS_PENDING, 1);
        Uri item = null;
        try {
            item = resolver.insert(MediaStore.Audio.Media.EXTERNAL_CONTENT_URI, values);
        } catch (Exception e) {
            Log.w("YtmExport", "MediaStore insert failed", e);
        }
        if (item == null) {
            return EXPORT_FAILED;
        }
        boolean ok = false;
        try (InputStream in = new FileInputStream(srcPath);
             OutputStream os = resolver.openOutputStream(item)) {
            if (os != null) {
                byte[] buf = new byte[16384];
                int n;
                while ((n = in.read(buf)) > 0) {
                    os.write(buf, 0, n);
                }
                os.flush();
                ok = true;
            }
        } catch (Exception e) {
            Log.w("YtmExport", "MediaStore write failed", e);
        }
        if (ok) {
            ContentValues ready = new ContentValues();
            ready.put(MediaStore.MediaColumns.IS_PENDING, 0);
            resolver.update(item, ready, null, null);
            return EXPORT_WRITTEN;
        }
        resolver.delete(item, null, null);
        return EXPORT_FAILED;
    }

    @Override
    protected void onActivityResult(int requestCode, int resultCode, Intent data) {
        super.onActivityResult(requestCode, resultCode, data);
        if (requestCode == REQ_OPEN_DOC) {
            int kind = pendingPickKind;
            pendingPickKind = 0;
            if (kind == 0) {
                return;
            }
            if (resultCode != RESULT_OK || data == null) {
                safeFilesPicked(kind, "");
                return;
            }
            ArrayList<Uri> uris = new ArrayList<>();
            ClipData clip = data.getClipData();
            if (clip != null) {
                for (int i = 0; i < clip.getItemCount(); i++) {
                    Uri u = clip.getItemAt(i).getUri();
                    if (u != null) {
                        uris.add(u);
                    }
                }
            } else if (data.getData() != null) {
                uris.add(data.getData());
            }
            new Thread(() -> {
                ArrayList<String> paths = new ArrayList<>();
                File dir = new File(getCacheDir(), "picked");
                if (!dir.exists()) {
                    dir.mkdirs();
                }
                for (int i = 0; i < uris.size(); i++) {
                    Uri uri = uris.get(i);
                    String name = queryDisplayName(uri);
                    if (name == null || name.isEmpty()) {
                        name = "file_" + i;
                    }
                    name = name.replaceAll("[\\r\\n/\\\\:]", "_");
                    File out = new File(dir, System.currentTimeMillis() + "_" + i + "_" + name);
                    try (InputStream in = getContentResolver().openInputStream(uri);
                         OutputStream os = new FileOutputStream(out)) {
                        if (in == null) {
                            continue;
                        }
                        byte[] buf = new byte[16384];
                        int n;
                        while ((n = in.read(buf)) > 0) {
                            os.write(buf, 0, n);
                        }
                        paths.add(out.getAbsolutePath());
                    } catch (Exception ignored) {
                    }
                }
                safeFilesPicked(kind, TextUtils.join("\n", paths));
            }).start();
        } else if (requestCode == REQ_SAVE_DOC) {
            int kind = pendingSaveKind;
            String srcPath = pendingSavePath;
            pendingSaveKind = 0;
            pendingSavePath = null;
            if (kind == 0 || srcPath == null) {
                return;
            }
            if (resultCode != RESULT_OK || data == null || data.getData() == null) {
                new File(srcPath).delete();
                safeSaveDone(kind, false, "");
                return;
            }
            Uri dest = data.getData();
            new Thread(() -> {
                boolean ok = false;
                String label = queryDisplayName(dest);
                try (InputStream in = new FileInputStream(srcPath);
                     OutputStream os = getContentResolver().openOutputStream(dest)) {
                    if (os != null) {
                        byte[] buf = new byte[16384];
                        int n;
                        while ((n = in.read(buf)) > 0) {
                            os.write(buf, 0, n);
                        }
                        os.flush();
                        ok = true;
                    }
                } catch (Exception ignored) {
                } finally {
                    new File(srcPath).delete();
                }
                safeSaveDone(kind, ok, label != null ? label : "");
            }).start();
        }
    }

    private String queryDisplayName(Uri uri) {
        try (Cursor c = getContentResolver().query(uri, new String[]{OpenableColumns.DISPLAY_NAME}, null, null, null)) {
            if (c != null && c.moveToFirst()) {
                int idx = c.getColumnIndex(OpenableColumns.DISPLAY_NAME);
                if (idx >= 0) {
                    return c.getString(idx);
                }
            }
        } catch (Exception ignored) {
        }
        return uri.getLastPathSegment();
    }

    private static void safeText(String text) {
        try {
            nativeOnImeText(text != null ? text : "");
        } catch (UnsatisfiedLinkError ignored) {
        }
    }

    private static void safeKey(int keyCode) {
        try {
            nativeOnImeKey(keyCode);
        } catch (UnsatisfiedLinkError ignored) {
        }
    }

    private static void safeImeHeight(int bottomPx) {
        try {
            nativeOnImeHeight(bottomPx);
        } catch (UnsatisfiedLinkError ignored) {
        }
    }

    private static void safeFilesPicked(int kind, String joinedPaths) {
        try {
            nativeOnFilesPicked(kind, joinedPaths != null ? joinedPaths : "");
        } catch (UnsatisfiedLinkError ignored) {
        }
    }

    private static void safeSaveDone(int kind, boolean ok, String label) {
        try {
            nativeOnSaveDone(kind, ok, label != null ? label : "");
        } catch (UnsatisfiedLinkError ignored) {
        }
    }

    private static void safeDeepLink(String url) {
        try {
            nativeOnDeepLink(url != null ? url : "");
        } catch (UnsatisfiedLinkError ignored) {
        }
    }

    private static void safeEnvironmentState(boolean metered, boolean powerSave) {
        try {
            nativeOnEnvironmentState(metered, powerSave);
        } catch (UnsatisfiedLinkError ignored) {
        }
    }

    private static SecretKey getOrCreateVaultKey() throws Exception {
        KeyStore ks = KeyStore.getInstance("AndroidKeyStore");
        ks.load(null);
        if (ks.containsAlias(VAULT_KEY_ALIAS)) {
            java.security.Key key = ks.getKey(VAULT_KEY_ALIAS, null);
            if (key instanceof SecretKey) {
                return (SecretKey) key;
            }
        }
        KeyGenerator kg = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore");
        kg.init(new KeyGenParameterSpec.Builder(
                VAULT_KEY_ALIAS,
                KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setKeySize(256)
                .build());
        return kg.generateKey();
    }

    public static byte[] sealSecret(byte[] plain) {
        if (plain == null) {
            return null;
        }
        synchronized (VAULT_LOCK) {
            try {
                SecretKey key = getOrCreateVaultKey();
                Cipher cipher = Cipher.getInstance("AES/GCM/NoPadding");
                cipher.init(Cipher.ENCRYPT_MODE, key);
                byte[] iv = cipher.getIV();
                byte[] ct = cipher.doFinal(plain);
                if (iv == null || iv.length != 12) {
                    return null;
                }
                byte[] out = new byte[12 + ct.length];
                System.arraycopy(iv, 0, out, 0, 12);
                System.arraycopy(ct, 0, out, 12, ct.length);
                return out;
            } catch (Exception e) {
                Log.w("YtmVault", "sealSecret failed", e);
                return null;
            }
        }
    }

    public static byte[] unsealSecret(byte[] blob) {
        if (blob == null || blob.length <= 12) {
            return null;
        }
        synchronized (VAULT_LOCK) {
            try {
                SecretKey key = getOrCreateVaultKey();
                Cipher cipher = Cipher.getInstance("AES/GCM/NoPadding");
                cipher.init(Cipher.DECRYPT_MODE, key, new GCMParameterSpec(128, blob, 0, 12));
                return cipher.doFinal(blob, 12, blob.length - 12);
            } catch (Exception e) {
                Log.w("YtmVault", "unsealSecret failed", e);
                return null;
            }
        }
    }
}
