package com.grapedjuice.ytmrs;

import android.app.Activity;
import android.app.NativeActivity;
import android.content.Context;
import android.graphics.Insets;
import android.graphics.drawable.ColorDrawable;
import android.os.Build;
import android.os.Bundle;
import android.text.Editable;
import android.text.InputType;
import android.text.SpannableStringBuilder;
import android.view.KeyEvent;
import android.view.MotionEvent;
import android.view.View;
import android.view.ViewGroup;
import android.view.WindowInsets;
import android.view.inputmethod.BaseInputConnection;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.InputConnection;
import android.view.inputmethod.InputMethodManager;

public class YtmActivity extends NativeActivity {
    private static final int KEY_BACKSPACE = 1;
    private static final int KEY_ENTER = 2;
    private static final int KEY_TAB = 3;
    private static final int KEY_ESCAPE = 4;

    private static native void nativeOnImePreedit(String text);
    private static native void nativeOnImeCommit(String text);
    private static native void nativeOnImeDelete(int beforeChars, int afterChars);
    private static native void nativeOnImeKey(int keyCode);

    private InputBridgeView bridgeView;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        getWindow().setBackgroundDrawable(new ColorDrawable(0xFF0C0C0C));
        View content = findViewById(android.R.id.content);
        if (content != null) {
            content.setOnApplyWindowInsetsListener((v, insets) -> {
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                    Insets bars = insets.getInsets(
                            WindowInsets.Type.systemBars()
                                    | WindowInsets.Type.displayCutout()
                                    | WindowInsets.Type.ime()
                    );
                    v.setPadding(bars.left, bars.top, bars.right, bars.bottom);
                    return WindowInsets.CONSUMED;
                } else {
                    v.setPadding(
                            insets.getSystemWindowInsetLeft(),
                            insets.getSystemWindowInsetTop(),
                            insets.getSystemWindowInsetRight(),
                            insets.getSystemWindowInsetBottom()
                    );
                    return insets.consumeSystemWindowInsets();
                }
            });
        }
        bridgeView = new InputBridgeView(this);
        addContentView(bridgeView, new ViewGroup.LayoutParams(1, 1));
        if (content != null) {
            content.requestApplyInsets();
        }
    }

    public static void setSoftInput(Activity activity, boolean show) {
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
                ytm.bridgeView.resetBuffer();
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
            }
        });
    }

    private static class InputBridgeView extends View {
        private final SpannableStringBuilder editable = new SpannableStringBuilder();

        InputBridgeView(Context context) {
            super(context);
            setFocusable(true);
            setFocusableInTouchMode(true);
            setClickable(false);
            setAlpha(0f);
        }

        void resetBuffer() {
            editable.clear();
        }

        @Override
        public boolean onTouchEvent(MotionEvent event) {
            return false;
        }

        @Override
        public boolean onCheckIsTextEditor() {
            return true;
        }

        @Override
        public InputConnection onCreateInputConnection(EditorInfo outAttrs) {
            outAttrs.inputType = InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_NORMAL;
            outAttrs.imeOptions = EditorInfo.IME_ACTION_SEARCH
                    | EditorInfo.IME_FLAG_NO_EXTRACT_UI
                    | EditorInfo.IME_FLAG_NO_FULLSCREEN;
            return new BridgeInputConnection(this, editable);
        }
    }

    private static class BridgeInputConnection extends BaseInputConnection {
        private final SpannableStringBuilder editable;

        BridgeInputConnection(View targetView, SpannableStringBuilder editable) {
            super(targetView, true);
            this.editable = editable;
        }

        @Override
        public Editable getEditable() {
            return editable;
        }

        private String activeComposing() {
            int start = getComposingSpanStart(editable);
            int end = getComposingSpanEnd(editable);
            if (start >= 0 && end >= start && end <= editable.length()) {
                return editable.subSequence(start, end).toString();
            }
            return "";
        }

        private void trimEditableIfIdle() {
            if (getComposingSpanStart(editable) < 0 && editable.length() > 256) {
                editable.delete(0, editable.length() - 128);
            }
        }

        @Override
        public boolean setComposingText(CharSequence text, int newCursorPosition) {
            boolean ok = super.setComposingText(text, newCursorPosition);
            safePreedit(activeComposing());
            return ok;
        }

        @Override
        public boolean commitText(CharSequence text, int newCursorPosition) {
            boolean ok = super.commitText(text, newCursorPosition);
            String s = text != null ? text.toString() : "";
            if ("\n".equals(s) || "\r\n".equals(s)) {
                safeKey(KEY_ENTER);
            } else {
                safeCommit(s);
            }
            trimEditableIfIdle();
            return ok;
        }

        @Override
        public boolean finishComposingText() {
            String leftover = activeComposing();
            boolean ok = super.finishComposingText();
            if (!leftover.isEmpty()) {
                safeCommit(leftover);
            }
            trimEditableIfIdle();
            return ok;
        }

        @Override
        public boolean deleteSurroundingText(int beforeLength, int afterLength) {
            boolean ok = super.deleteSurroundingText(beforeLength, afterLength);
            if (beforeLength > 0 || afterLength > 0) {
                safeDelete(Math.max(0, beforeLength), Math.max(0, afterLength));
            }
            return ok;
        }

        @Override
        public boolean sendKeyEvent(KeyEvent event) {
            if (event.getAction() == KeyEvent.ACTION_DOWN) {
                int code = event.getKeyCode();
                if (code == KeyEvent.KEYCODE_DEL) {
                    if (editable.length() > 0) {
                        editable.delete(editable.length() - 1, editable.length());
                    }
                    safeKey(KEY_BACKSPACE);
                    return true;
                } else if (code == KeyEvent.KEYCODE_ENTER || code == KeyEvent.KEYCODE_NUMPAD_ENTER) {
                    safeKey(KEY_ENTER);
                    return true;
                } else if (code == KeyEvent.KEYCODE_TAB) {
                    safeKey(KEY_TAB);
                    return true;
                } else if (code == KeyEvent.KEYCODE_ESCAPE) {
                    safeKey(KEY_ESCAPE);
                    return true;
                }
                int unicode = event.getUnicodeChar();
                if (unicode > 0 && !Character.isISOControl(unicode)) {
                    String s = new String(Character.toChars(unicode));
                    editable.append(s);
                    safeCommit(s);
                    return true;
                }
            }
            return super.sendKeyEvent(event);
        }

        @Override
        public boolean performEditorAction(int editorAction) {
            safeKey(KEY_ENTER);
            return true;
        }
    }

    private static void safePreedit(String text) {
        try {
            nativeOnImePreedit(text != null ? text : "");
        } catch (UnsatisfiedLinkError ignored) {
        }
    }

    private static void safeCommit(String text) {
        try {
            nativeOnImeCommit(text != null ? text : "");
        } catch (UnsatisfiedLinkError ignored) {
        }
    }

    private static void safeDelete(int beforeChars, int afterChars) {
        try {
            nativeOnImeDelete(beforeChars, afterChars);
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
