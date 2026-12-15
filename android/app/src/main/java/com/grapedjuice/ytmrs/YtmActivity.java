package com.grapedjuice.ytmrs;

import android.Manifest;
import android.app.Activity;
import android.app.NativeActivity;
import android.content.Context;
import android.content.pm.PackageManager;
import android.graphics.drawable.ColorDrawable;
import android.os.Build;
import android.os.Bundle;
import android.text.Editable;
import android.text.InputType;
import android.text.TextWatcher;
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

public class YtmActivity extends NativeActivity {
    static {
        System.loadLibrary("ytm_rs");
    }

    private static final int KEY_BACKSPACE = 1;
    private static final int KEY_ENTER = 2;
    private static final int KEY_TAB = 3;
    private static final int KEY_ESCAPE = 4;

    private static native void nativeOnImeText(String text);
    private static native void nativeOnImeKey(int keyCode);
    private static native boolean nativeOnBack();

    private EditText bridgeView;
    private boolean suppressWatcher = false;
    private String prevText = "";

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

        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            if (checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED) {
                requestPermissions(new String[]{Manifest.permission.POST_NOTIFICATIONS}, 101);
            }
            getOnBackInvokedDispatcher().registerOnBackInvokedCallback(
                    OnBackInvokedDispatcher.PRIORITY_DEFAULT,
                    this::handleBackAction
            );
        }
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
            if (show) {
                if (clearBuffer) {
                    ytm.suppressWatcher = true;
                    ytm.bridgeView.setText("");
                    ytm.prevText = "";
                    ytm.suppressWatcher = false;
                }
                ytm.bridgeView.requestFocus();
                imm.restartInput(ytm.bridgeView);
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
}
