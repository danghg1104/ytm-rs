package com.grapedjuice.ytmrs;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Service;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.content.pm.ServiceInfo;
import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.media.AudioAttributes;
import android.media.AudioFocusRequest;
import android.media.AudioManager;
import android.media.MediaMetadata;
import android.media.session.MediaSession;
import android.media.session.PlaybackState;
import android.os.Build;
import android.os.Handler;
import android.os.IBinder;
import android.os.Looper;
import android.os.PowerManager;

import java.io.InputStream;
import java.net.HttpURLConnection;
import java.net.URL;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;

public class MediaPlaybackService extends Service {
    static {
        System.loadLibrary("ytm_rs");
    }

    private static final String CHANNEL_ID = "ytmrs_playback";
    private static final int NOTIFICATION_ID = 1001;
    private static final long WAKELOCK_TIMEOUT_MS = 4L * 60L * 60L * 1000L;

    private static final String ACTION_PLAY_PAUSE = "com.grapedjuice.ytmrs.ACTION_PLAY_PAUSE";
    private static final String ACTION_NEXT = "com.grapedjuice.ytmrs.ACTION_NEXT";
    private static final String ACTION_PREV = "com.grapedjuice.ytmrs.ACTION_PREV";
    private static final String ACTION_STOP = "com.grapedjuice.ytmrs.ACTION_STOP";

    private static final int EVENT_PLAY = 1;
    private static final int EVENT_PAUSE = 2;
    private static final int EVENT_TOGGLE = 3;
    private static final int EVENT_NEXT = 4;
    private static final int EVENT_PREV = 5;
    private static final int EVENT_STOP = 6;
    private static final int EVENT_SEEK_TO = 7;
    private static final int EVENT_DUCK = 8;

    private static native void nativeOnMediaEvent(int code, long arg);

    private static volatile MediaPlaybackService activeInstance;

    private MediaSession mediaSession;
    private AudioManager audioManager;
    private AudioFocusRequest focusRequest;
    private PowerManager.WakeLock wakeLock;
    private boolean pausedByFocusLoss = false;
    private boolean noisyRegistered = false;
    private boolean isForeground = false;

    private final Handler mainHandler = new Handler(Looper.getMainLooper());
    private final ExecutorService artExecutor = Executors.newSingleThreadExecutor();

    private String currentTitle = "Dansic";
    private String currentArtist = "";
    private String currentAlbum = "";
    private String currentCover = "";
    private Bitmap currentCoverBitmap = null;
    private boolean currentPlaying = false;
    private long currentPosMs = 0;
    private long currentDurationMs = 0;

    private final BroadcastReceiver noisyReceiver = new BroadcastReceiver() {
        @Override
        public void onReceive(Context context, Intent intent) {
            if (AudioManager.ACTION_AUDIO_BECOMING_NOISY.equals(intent.getAction()) && currentPlaying) {
                safeDispatch(EVENT_PAUSE, 0);
            }
        }
    };

    public static void updateState(
            Context context,
            String title,
            String artist,
            String album,
            String cover,
            boolean playing,
            long posMs,
            long durationMs
    ) {
        Intent intent = new Intent(context, MediaPlaybackService.class);
        intent.putExtra("title", title != null ? title : "");
        intent.putExtra("artist", artist != null ? artist : "");
        intent.putExtra("album", album != null ? album : "");
        intent.putExtra("cover", cover != null ? cover : "");
        intent.putExtra("playing", playing);
        intent.putExtra("posMs", posMs);
        intent.putExtra("durationMs", durationMs);

        if (playing && Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            context.startForegroundService(intent);
        } else {
            try {
                context.startService(intent);
            } catch (IllegalStateException ignored) {
            }
        }
    }

    public static void updateDirectPlaybackState(boolean playing, long posMs) {
        MediaPlaybackService svc = activeInstance;
        if (svc != null) {
            svc.mainHandler.post(() -> svc.applyPlaybackState(playing, posMs));
        }
    }

    @Override
    public void onCreate() {
        super.onCreate();
        activeInstance = this;
        createNotificationChannel();

        PowerManager pm = (PowerManager) getSystemService(Context.POWER_SERVICE);
        if (pm != null) {
            wakeLock = pm.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "Dansic:Playback");
            wakeLock.setReferenceCounted(false);
        }

        IntentFilter filter = new IntentFilter(AudioManager.ACTION_AUDIO_BECOMING_NOISY);
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            registerReceiver(noisyReceiver, filter, Context.RECEIVER_NOT_EXPORTED);
        } else {
            registerReceiver(noisyReceiver, filter);
        }
        noisyRegistered = true;

        audioManager = (AudioManager) getSystemService(Context.AUDIO_SERVICE);
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O && audioManager != null) {
            AudioAttributes attrs = new AudioAttributes.Builder()
                    .setUsage(AudioAttributes.USAGE_MEDIA)
                    .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
                    .build();
            focusRequest = new AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
                    .setAudioAttributes(attrs)
                    .setWillPauseWhenDucked(false)
                    .setOnAudioFocusChangeListener(focusChange -> {
                        if (focusChange == AudioManager.AUDIOFOCUS_LOSS) {
                            pausedByFocusLoss = false;
                            safeDispatch(EVENT_DUCK, 0);
                            safeDispatch(EVENT_PAUSE, 0);
                        } else if (focusChange == AudioManager.AUDIOFOCUS_LOSS_TRANSIENT) {
                            safeDispatch(EVENT_DUCK, 0);
                            if (currentPlaying) {
                                pausedByFocusLoss = true;
                                safeDispatch(EVENT_PAUSE, 0);
                            }
                        } else if (focusChange == AudioManager.AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK) {
                            safeDispatch(EVENT_DUCK, 1);
                        } else if (focusChange == AudioManager.AUDIOFOCUS_GAIN) {
                            safeDispatch(EVENT_DUCK, 0);
                            if (pausedByFocusLoss) {
                                pausedByFocusLoss = false;
                                safeDispatch(EVENT_PLAY, 0);
                            }
                        }
                    })
                    .build();
        }

        mediaSession = new MediaSession(this, "Dansic");
        mediaSession.setCallback(new MediaSession.Callback() {
            @Override
            public void onPlay() {
                safeDispatch(EVENT_PLAY, 0);
            }

            @Override
            public void onPause() {
                safeDispatch(EVENT_PAUSE, 0);
            }

            @Override
            public void onSkipToNext() {
                safeDispatch(EVENT_NEXT, 0);
            }

            @Override
            public void onSkipToPrevious() {
                safeDispatch(EVENT_PREV, 0);
            }

            @Override
            public void onStop() {
                safeDispatch(EVENT_STOP, 0);
            }

            @Override
            public void onSeekTo(long pos) {
                safeDispatch(EVENT_SEEK_TO, pos);
            }
        });
        mediaSession.setActive(true);
    }

    @Override
    public int onStartCommand(Intent intent, int flags, int startId) {
        if (intent != null) {
            String action = intent.getAction();
            if (ACTION_PLAY_PAUSE.equals(action)) {
                safeDispatch(EVENT_TOGGLE, 0);
                return START_STICKY;
            } else if (ACTION_NEXT.equals(action)) {
                safeDispatch(EVENT_NEXT, 0);
                return START_STICKY;
            } else if (ACTION_PREV.equals(action)) {
                safeDispatch(EVENT_PREV, 0);
                return START_STICKY;
            } else if (ACTION_STOP.equals(action)) {
                safeDispatch(EVENT_DUCK, 0);
                safeDispatch(EVENT_STOP, 0);
                releaseWakeLock();
                stopForeground(STOP_FOREGROUND_REMOVE);
                stopSelf();
                return START_NOT_STICKY;
            }

            if (intent.hasExtra("title")) {
                String title = intent.getStringExtra("title");
                currentTitle = title != null ? title : "";
            }
            if (intent.hasExtra("artist")) {
                String artist = intent.getStringExtra("artist");
                currentArtist = artist != null ? artist : "";
            }
            if (intent.hasExtra("album")) {
                String album = intent.getStringExtra("album");
                currentAlbum = album != null ? album : "";
            }
            if (intent.hasExtra("cover")) {
                String cover = intent.getStringExtra("cover");
                String nextCover = cover != null ? cover : "";
                if (!nextCover.equals(currentCover)) {
                    currentCover = nextCover;
                    currentCoverBitmap = null;
                    if (!currentCover.isEmpty()) {
                        fetchCoverAsync(currentCover);
                    }
                }
            }
            boolean nextPlaying = intent.getBooleanExtra("playing", currentPlaying);
            long nextPosMs = intent.getLongExtra("posMs", currentPosMs);
            currentDurationMs = intent.getLongExtra("durationMs", currentDurationMs);
            applyPlaybackState(nextPlaying, nextPosMs);
            return START_STICKY;
        }

        applyPlaybackState(currentPlaying, currentPosMs);
        return START_STICKY;
    }

    private void applyPlaybackState(boolean playing, long posMs) {
        currentPlaying = playing;
        if (posMs >= 0) {
            currentPosMs = posMs;
        }
        if (currentPlaying) {
            acquireWakeLock();
            if (audioManager != null && focusRequest != null && Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                audioManager.requestAudioFocus(focusRequest);
            }
        } else {
            releaseWakeLock();
        }

        updateSession();
        Notification notification = buildNotification();
        if (currentPlaying) {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                startForeground(NOTIFICATION_ID, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK);
            } else {
                startForeground(NOTIFICATION_ID, notification);
            }
            isForeground = true;
        } else {
            if (isForeground) {
                stopForeground(STOP_FOREGROUND_DETACH);
                isForeground = false;
            }
            NotificationManager nm = getSystemService(NotificationManager.class);
            if (nm != null) {
                nm.notify(NOTIFICATION_ID, notification);
            }
        }
    }

    private void acquireWakeLock() {
        if (wakeLock != null && !wakeLock.isHeld()) {
            wakeLock.acquire(WAKELOCK_TIMEOUT_MS);
        }
    }

    private void releaseWakeLock() {
        if (wakeLock != null && wakeLock.isHeld()) {
            wakeLock.release();
        }
    }

    private void fetchCoverAsync(String targetUrl) {
        artExecutor.execute(() -> {
            Bitmap bmp = loadBitmap(targetUrl);
            if (bmp == null) {
                return;
            }
            mainHandler.post(() -> {
                if (!targetUrl.equals(currentCover) || mediaSession == null) {
                    return;
                }
                currentCoverBitmap = bmp;
                updateSession();
                NotificationManager nm = getSystemService(NotificationManager.class);
                if (nm != null) {
                    nm.notify(NOTIFICATION_ID, buildNotification());
                }
            });
        });
    }

    private static Bitmap loadBitmap(String src) {
        try {
            Bitmap raw;
            if (src.startsWith("http://") || src.startsWith("https://")) {
                HttpURLConnection conn = (HttpURLConnection) new URL(src).openConnection();
                conn.setConnectTimeout(5000);
                conn.setReadTimeout(5000);
                conn.setInstanceFollowRedirects(true);
                try (InputStream in = conn.getInputStream()) {
                    raw = BitmapFactory.decodeStream(in);
                } finally {
                    conn.disconnect();
                }
            } else {
                String path = src.startsWith("file://") ? src.substring(7) : src;
                raw = BitmapFactory.decodeFile(path);
            }
            if (raw == null) {
                return null;
            }
            int maxDim = 512;
            int w = raw.getWidth();
            int h = raw.getHeight();
            if (w <= maxDim && h <= maxDim) {
                return raw;
            }
            float scale = Math.min((float) maxDim / w, (float) maxDim / h);
            return Bitmap.createScaledBitmap(raw, Math.max(1, Math.round(w * scale)), Math.max(1, Math.round(h * scale)), true);
        } catch (Exception ignored) {
            return null;
        }
    }

    private void updateSession() {
        if (mediaSession == null) {
            return;
        }
        MediaMetadata.Builder meta = new MediaMetadata.Builder()
                .putString(MediaMetadata.METADATA_KEY_TITLE, currentTitle.isEmpty() ? "Dansic" : currentTitle)
                .putString(MediaMetadata.METADATA_KEY_ARTIST, currentArtist);
        if (!currentAlbum.isEmpty()) {
            meta.putString(MediaMetadata.METADATA_KEY_ALBUM, currentAlbum);
        }
        if (currentDurationMs > 0) {
            meta.putLong(MediaMetadata.METADATA_KEY_DURATION, currentDurationMs);
        }
        if (currentCoverBitmap != null) {
            meta.putBitmap(MediaMetadata.METADATA_KEY_ALBUM_ART, currentCoverBitmap);
        }
        mediaSession.setMetadata(meta.build());

        long actions = PlaybackState.ACTION_PLAY
                | PlaybackState.ACTION_PAUSE
                | PlaybackState.ACTION_PLAY_PAUSE
                | PlaybackState.ACTION_SKIP_TO_NEXT
                | PlaybackState.ACTION_SKIP_TO_PREVIOUS
                | PlaybackState.ACTION_STOP
                | PlaybackState.ACTION_SEEK_TO;
        int state = currentPlaying ? PlaybackState.STATE_PLAYING : PlaybackState.STATE_PAUSED;
        PlaybackState playbackState = new PlaybackState.Builder()
                .setActions(actions)
                .setState(state, currentPosMs, currentPlaying ? 1.0f : 0.0f)
                .build();
        mediaSession.setPlaybackState(playbackState);
    }

    private Notification buildNotification() {
        PendingIntent prevIntent = serviceIntent(ACTION_PREV, 1);
        PendingIntent toggleIntent = serviceIntent(ACTION_PLAY_PAUSE, 2);
        PendingIntent nextIntent = serviceIntent(ACTION_NEXT, 3);
        PendingIntent stopIntent = serviceIntent(ACTION_STOP, 4);

        Intent launchIntent = getPackageManager().getLaunchIntentForPackage(getPackageName());
        PendingIntent contentIntent = launchIntent != null
                ? PendingIntent.getActivity(this, 0, launchIntent, PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_IMMUTABLE)
                : null;

        int toggleIcon = currentPlaying ? android.R.drawable.ic_media_pause : android.R.drawable.ic_media_play;
        String toggleLabel = currentPlaying ? "Pause" : "Play";

        Notification.Builder builder = Build.VERSION.SDK_INT >= Build.VERSION_CODES.O
                ? new Notification.Builder(this, CHANNEL_ID)
                : new Notification.Builder(this);

        builder.setContentTitle(currentTitle.isEmpty() ? "Dansic" : currentTitle)
                .setContentText(currentArtist)
                .setSmallIcon(R.drawable.ic_stat_dan_music)
                .setOngoing(currentPlaying)
                .setOnlyAlertOnce(true)
                .setDeleteIntent(stopIntent)
                .addAction(new Notification.Action.Builder(android.R.drawable.ic_media_previous, "Previous", prevIntent).build())
                .addAction(new Notification.Action.Builder(toggleIcon, toggleLabel, toggleIntent).build())
                .addAction(new Notification.Action.Builder(android.R.drawable.ic_media_next, "Next", nextIntent).build())
                .setStyle(new Notification.MediaStyle()
                        .setMediaSession(mediaSession.getSessionToken())
                        .setShowActionsInCompactView(0, 1, 2));

        if (currentCoverBitmap != null) {
            builder.setLargeIcon(currentCoverBitmap);
        }
        if (contentIntent != null) {
            builder.setContentIntent(contentIntent);
        }
        return builder.build();
    }

    private PendingIntent serviceIntent(String action, int requestCode) {
        Intent intent = new Intent(this, MediaPlaybackService.class);
        intent.setAction(action);
        return PendingIntent.getService(this, requestCode, intent, PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_IMMUTABLE);
    }

    private void createNotificationChannel() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            NotificationChannel channel = new NotificationChannel(
                    CHANNEL_ID,
                    "Playback",
                    NotificationManager.IMPORTANCE_LOW
            );
            channel.setDescription("Dansic playback controls");
            NotificationManager manager = getSystemService(NotificationManager.class);
            if (manager != null) {
                manager.createNotificationChannel(channel);
            }
        }
    }

    private static void safeDispatch(int code, long arg) {
        try {
            nativeOnMediaEvent(code, arg);
        } catch (UnsatisfiedLinkError ignored) {
        }
    }

    @Override
    public void onDestroy() {
        if (activeInstance == this) {
            activeInstance = null;
        }
        safeDispatch(EVENT_DUCK, 0);
        releaseWakeLock();
        if (noisyRegistered) {
            try {
                unregisterReceiver(noisyReceiver);
            } catch (IllegalArgumentException ignored) {
            }
            noisyRegistered = false;
        }
        mainHandler.removeCallbacksAndMessages(null);
        artExecutor.shutdownNow();
        isForeground = false;
        if (audioManager != null && focusRequest != null && Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            audioManager.abandonAudioFocusRequest(focusRequest);
        }
        if (mediaSession != null) {
            mediaSession.setActive(false);
            mediaSession.release();
            mediaSession = null;
        }
        super.onDestroy();
    }

    @Override
    public IBinder onBind(Intent intent) {
        return null;
    }
}
