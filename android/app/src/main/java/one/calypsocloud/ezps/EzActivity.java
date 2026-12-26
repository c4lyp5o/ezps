package one.calypsocloud.ezps;

import android.app.AlertDialog;
import android.app.NativeActivity;
import android.content.ClipData;
import android.content.Intent;
import android.database.Cursor;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.provider.OpenableColumns;
import android.text.InputType;
import android.view.Display;
import android.view.View;
import android.view.WindowInsets;
import android.view.WindowInsetsController;
import android.view.WindowManager;
import android.widget.EditText;
import android.widget.LinearLayout;
import android.window.OnBackInvokedDispatcher;

import java.io.File;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.util.ArrayList;
import java.util.List;
import java.util.Locale;
import java.util.concurrent.atomic.AtomicInteger;

/**
 * The emulator runs in native code (Rust, libezps_android.so). This class
 * only adds what native code cannot do itself: full screen, the system file
 * picker for choosing games, and a dialog to type or paste a cheat code into.
 * Native code calls {@link #openGame()} or {@link #askCheat} and polls
 * {@link #takePicked()} or {@link #takeCheat()}, and polls {@link #takeBack()} for the Back
 * button (Android 13 and newer no longer send it as a key event).
 */
public class EzActivity extends NativeActivity {
    private static final int PICK_GAME = 1;
    /** The longest disc has about 850 MB; anything bigger is no game. */
    private static final long MAX_FILE = 1L << 30;

    /** The picker's answer: paths, one a line, "" when cancelled, "!reason" on failure. */
    private volatile String picked;

    /** How far the copy is, "" when there is none. */
    private volatile String progress = "";

    /** The cheat dialog's answer: "code\nname", or "" when cancelled. */
    private volatile String cheat;

    /** Back presses not yet seen by native code. */
    private final AtomicInteger backs = new AtomicInteger();

    /** Pixels at the top that the status bar (also while hidden) or the camera takes. */
    private volatile int topInset;

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        getWindow().getDecorView().setOnApplyWindowInsetsListener((view, insets) -> {
            topInset = topOf(insets);
            return view.onApplyWindowInsets(insets);
        });
        if (Build.VERSION.SDK_INT >= 28) {
            // Use the whole screen, notch or not.
            WindowManager.LayoutParams lp = getWindow().getAttributes();
            lp.layoutInDisplayCutoutMode = WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES;
            getWindow().setAttributes(lp);
        }
        preferEvenRefresh();
        immersive();
        if (Build.VERSION.SDK_INT >= 33) {
            // Back pauses the game or leaves a menu; native code decides,
            // and calls finish() when there is nothing to go back to.
            getOnBackInvokedDispatcher().registerOnBackInvokedCallback(
                    OnBackInvokedDispatcher.PRIORITY_DEFAULT, backs::incrementAndGet);
        }
    }

    /**
     * The game makes 60 frames a second, which a screen at 90 or 144 Hz cannot
     * show evenly. If this one has such rates, ask for its lowest multiple of 60.
     */
    @SuppressWarnings("deprecation")
    private void preferEvenRefresh() {
        Display display = getWindowManager().getDefaultDisplay();
        Display.Mode now = display.getMode();
        Display.Mode best = null;
        boolean uneven = false;
        for (Display.Mode m : display.getSupportedModes()) {
            if (m.getPhysicalWidth() != now.getPhysicalWidth() || m.getPhysicalHeight() != now.getPhysicalHeight()) {
                continue;
            }
            float times = m.getRefreshRate() / 60;
            if (Math.round(times) < 1 || Math.abs(times / Math.round(times) - 1) > 0.005f) {
                uneven = true;
            } else if (best == null || m.getRefreshRate() < best.getRefreshRate()) {
                best = m;
            }
        }
        if (uneven && best != null) {
            WindowManager.LayoutParams lp = getWindow().getAttributes();
            lp.preferredDisplayModeId = best.getModeId();
            getWindow().setAttributes(lp);
        }
    }

    @SuppressWarnings("deprecation")
    private static int topOf(WindowInsets insets) {
        if (Build.VERSION.SDK_INT >= 30) {
            return insets.getInsetsIgnoringVisibility(
                    WindowInsets.Type.statusBars() | WindowInsets.Type.displayCutout()).top;
        }
        int bar = insets.getStableInsetTop();
        if (Build.VERSION.SDK_INT >= 28 && insets.getDisplayCutout() != null) {
            return Math.max(bar, insets.getDisplayCutout().getSafeInsetTop());
        }
        return bar;
    }

    /** Called from native code: how far down the picture must start in portrait. */
    public int topInset() {
        return topInset;
    }

    /** Called from native code: whether Back was pressed since the last call. */
    public boolean takeBack() {
        return backs.getAndUpdate(n -> Math.max(0, n - 1)) > 0;
    }

    @Override
    public void onWindowFocusChanged(boolean focused) {
        super.onWindowFocusChanged(focused);
        if (focused) {
            immersive();
        }
    }

    /** Hide the status and navigation bars; a swipe brings them back briefly. */
    @SuppressWarnings("deprecation")
    private void immersive() {
        if (Build.VERSION.SDK_INT >= 30) {
            getWindow().setDecorFitsSystemWindows(false);
            WindowInsetsController c = getWindow().getInsetsController();
            if (c != null) {
                c.hide(WindowInsets.Type.systemBars());
                c.setSystemBarsBehavior(WindowInsetsController.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE);
            }
        } else {
            getWindow().getDecorView().setSystemUiVisibility(
                    View.SYSTEM_UI_FLAG_IMMERSIVE_STICKY
                            | View.SYSTEM_UI_FLAG_FULLSCREEN
                            | View.SYSTEM_UI_FLAG_HIDE_NAVIGATION
                            | View.SYSTEM_UI_FLAG_LAYOUT_FULLSCREEN
                            | View.SYSTEM_UI_FLAG_LAYOUT_HIDE_NAVIGATION
                            | View.SYSTEM_UI_FLAG_LAYOUT_STABLE);
        }
    }

    /** Called from native code: show the system file picker. */
    public void openGame() {
        runOnUiThread(() -> {
            Intent i = new Intent(Intent.ACTION_OPEN_DOCUMENT);
            i.addCategory(Intent.CATEGORY_OPENABLE);
            // Disc images have no registered type, so offer every file. A cue
            // sheet and the tracks it names are picked together.
            i.setType("*/*");
            i.putExtra(Intent.EXTRA_ALLOW_MULTIPLE, true);
            try {
                startActivityForResult(i, PICK_GAME);
            } catch (RuntimeException e) {
                picked = "!no file picker on this device";
            }
        });
    }

    /** Called from native code: ask for a cheat code and a name for it. */
    @SuppressWarnings("deprecation")
    public void askCheat(String code, String name) {
        runOnUiThread(() -> {
            AlertDialog.Builder dialog = new AlertDialog.Builder(
                    this, android.R.style.Theme_DeviceDefault_Dialog_Alert);
            EditText codeField = field(dialog, "Code, like 800A1234 0063", code);
            codeField.setInputType(InputType.TYPE_CLASS_TEXT
                    | InputType.TYPE_TEXT_FLAG_CAP_CHARACTERS | InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS);
            EditText nameField = field(dialog, "Name, if you like", name);
            nameField.setInputType(InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_FLAG_CAP_SENTENCES);
            LinearLayout fields = new LinearLayout(dialog.getContext());
            fields.setOrientation(LinearLayout.VERTICAL);
            int pad = Math.round(20 * getResources().getDisplayMetrics().density);
            fields.setPadding(pad, pad / 2, pad, 0);
            fields.addView(codeField);
            fields.addView(nameField);
            // Also when it comes back with a mistyped code: go on at its end.
            codeField.setSelection(codeField.length());
            codeField.requestFocus();
            AlertDialog shown = dialog.setTitle("Add a cheat code")
                    .setView(fields)
                    .setPositiveButton("Add", (d, which) -> cheat = line(codeField) + "\n" + line(nameField))
                    .setNegativeButton("Cancel", (d, which) -> cheat = "")
                    .setOnCancelListener(d -> cheat = "")
                    .create();
            shown.getWindow().setSoftInputMode(WindowManager.LayoutParams.SOFT_INPUT_STATE_ALWAYS_VISIBLE);
            shown.show();
        });
    }

    private static EditText field(AlertDialog.Builder dialog, String hint, String text) {
        EditText field = new EditText(dialog.getContext());
        field.setHint(hint);
        field.setText(text);
        field.setSingleLine();
        return field;
    }

    private static String line(EditText field) {
        return field.getText().toString().replace('\n', ' ');
    }

    /** Called from native code: the cheat dialog's answer once it has one, else null. */
    public String takeCheat() {
        String c = cheat;
        cheat = null;
        return c;
    }

    /** Called from native code: the picker's answer once it has one, else null. */
    public String takePicked() {
        String p = picked;
        picked = null;
        return p;
    }

    @Override
    @SuppressWarnings("deprecation")
    protected void onActivityResult(int request, int result, Intent data) {
        super.onActivityResult(request, result, data);
        if (request != PICK_GAME) {
            return;
        }
        List<Uri> uris = new ArrayList<>();
        if (result == RESULT_OK && data != null) {
            ClipData several = data.getClipData();
            if (several != null) {
                for (int n = 0; n < several.getItemCount(); n++) {
                    uris.add(several.getItemAt(n).getUri());
                }
            } else if (data.getData() != null) {
                uris.add(data.getData());
            }
        }
        if (uris.isEmpty()) {
            picked = "";
            return;
        }
        progress = "Copying...";
        // Copying a disc takes a while: not on the UI thread.
        new Thread(() -> {
            String answer = copyAll(uris);
            progress = "";
            picked = answer;
        }).start();
    }

    /** Called from native code: how far the copy is, for the player to read. */
    public String progress() {
        return progress;
    }

    /** Copy the chosen files into the app's folder; returns their paths, the one to play first. */
    private String copyAll(List<Uri> uris) {
        File dir = new File(getFilesDir(), "roms");
        if (!dir.isDirectory() && !dir.mkdirs()) {
            return "!cannot create " + dir;
        }
        long size = 0;
        for (Uri uri : uris) {
            size += sizeOf(uri);
        }
        if (size > dir.getUsableSpace()) {
            return "!there is not enough free space on this device";
        }
        // Copy under other names first: a copy that fails must not harm a
        // game that is there already.
        List<File> parts = new ArrayList<>();
        List<File> files = new ArrayList<>();
        try {
            long[] done = {0};
            for (Uri uri : uris) {
                File out = new File(dir, displayName(uri));
                File part = new File(dir, out.getName() + ".part");
                parts.add(part);
                copy(uri, part, done, size);
                if (out.getName().toLowerCase(Locale.ROOT).endsWith(".cue")) {
                    files.add(0, out);
                } else {
                    files.add(out);
                }
            }
            for (File out : files) {
                if (!new File(dir, out.getName() + ".part").renameTo(out)) {
                    throw new IOException("cannot write " + out.getName());
                }
            }
        } catch (IOException | RuntimeException e) {
            for (File part : parts) {
                //noinspection ResultOfMethodCallIgnored
                part.delete();
            }
            return "!" + e.getMessage();
        }
        StringBuilder paths = new StringBuilder();
        for (File out : files) {
            paths.append(out.getAbsolutePath()).append('\n');
        }
        return paths.toString();
    }

    private void copy(Uri uri, File out, long[] done, long size) throws IOException {
        try (InputStream in = getContentResolver().openInputStream(uri);
             OutputStream os = new FileOutputStream(out)) {
            if (in == null) {
                throw new IOException("cannot read the file");
            }
            byte[] buf = new byte[1 << 18];
            long total = 0;
            int n;
            while ((n = in.read(buf)) > 0) {
                total += n;
                if (total > MAX_FILE) {
                    throw new IOException("too large for a PlayStation disc");
                }
                os.write(buf, 0, n);
                done[0] += n;
                if (size > 0) {
                    progress = "Copying... " + Math.min(100, done[0] * 100 / size) + "%";
                }
            }
        }
    }

    /** The file's size, 0 when nobody knows. */
    private long sizeOf(Uri uri) {
        try (Cursor c = getContentResolver().query(
                uri, new String[] {OpenableColumns.SIZE}, null, null, null)) {
            return c != null && c.moveToFirst() ? Math.max(0, c.getLong(0)) : 0;
        } catch (RuntimeException e) {
            return 0;
        }
    }

    /** The file's own name, made safe to store under. */
    private String displayName(Uri uri) {
        String name = null;
        try (Cursor c = getContentResolver().query(
                uri, new String[] {OpenableColumns.DISPLAY_NAME}, null, null, null)) {
            if (c != null && c.moveToFirst()) {
                name = c.getString(0);
            }
        } catch (RuntimeException ignored) {
            // Fall back to a generic name below.
        }
        if (name == null || name.isEmpty()) {
            name = "game.bin";
        }
        name = name.replaceAll("[\\\\/:*?\"<>|\\x00-\\x1f]", "_");
        if (name.startsWith(".")) {
            name = "_" + name;
        }
        return name;
    }
}
