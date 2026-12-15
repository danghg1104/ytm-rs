package com.grapedjuice.ytmrs;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Service;
import android.content.Context;
import android.content.Intent;
import android.content.pm.ServiceInfo;
import android.media.AudioAttributes;
import android.media.AudioFocusRequest;
import android.media.AudioManager;
import android.media.MediaMetadata;
import android.media.session.MediaSession;
import android.media.session.PlaybackState;
import android.os.Build;
import android.os.IBinder;

public class MediaPlaybackService extends Service {
    static {
        System.loadLibrary("ytm_rs");
    }

    private static final String CHANNEL_ID = "ytmrs_playback";
    private static final int NOTIFICATION_ID = 1001;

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

    private static native void nativeOnMediaEvent(int code, long arg);

    private MediaSession mediaSession;
    private AudioManager audioManager;
    private AudioFocusRequest focusRequest;
    private boolean pausedByFocusLoss = false;

    private String currentTitle = "Dan Music";
    private String currentArtist = "";
    private boolean currentPlaying = false;
    private long currentPosMs = 0;
    private long currentDurationMs = 0;

    public static void updateState(
            Context context,
            String title,
            String artist,
            boolean playing,
            long posMs,
            long durationMs
    ) {
        Intent intent = new Intent(context, MediaPlaybackService.class);
        intent.putExtra("title", title != null ? title : "");
        intent.putExtra("artist", artist != null ? artist : "");
        intent.putExtra("playing", playing);
        intent.putExtra("posMs", posMs);
        intent.putExtra("durationMs", durationMs);

        if (playing && Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            context.startForegroundService(intent);
        } else {
            context.startService(intent);
        }
    }

    @Override
    public void onCreate() {
        super.onCreate();
        createNotificationChannel();

        audioManager = (AudioManager) getSystemService(Context.AUDIO_SERVICE);
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O && audioManager != null) {
            AudioAttributes attrs = new AudioAttributes.Builder()
                    .setUsage(AudioAttributes.USAGE_MEDIA)
                    .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
                    .build();
            focusRequest = new AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
                    .setAudioAttributes(attrs)
                    .setOnAudioFocusChangeListener(focusChange -> {
                        if (focusChange == AudioManager.AUDIOFOCUS_LOSS) {
                            pausedByFocusLoss = false;
                            safeDispatch(EVENT_PAUSE, 0);
                        } else if (focusChange == AudioManager.AUDIOFOCUS_LOSS_TRANSIENT) {
                            if (currentPlaying) {
                                pausedByFocusLoss = true;
                                safeDispatch(EVENT_PAUSE, 0);
                            }
                        } else if (focusChange == AudioManager.AUDIOFOCUS_GAIN) {
                            if (pausedByFocusLoss) {
                                pausedByFocusLoss = false;
                                safeDispatch(EVENT_PLAY, 0);
                            }
                        }
                    })
                    .build();
        }

        mediaSession = new MediaSession(this, "ytm-rs");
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
                safeDispatch(EVENT_STOP, 0);
                stopForeground(STOP_FOREGROUND_REMOVE);
                stopSelf();
                return START_NOT_STICKY;
            }

            if (intent.hasExtra("title")) {
                currentTitle = intent.getStringExtra("title");
            }
            if (intent.hasExtra("artist")) {
                currentArtist = intent.getStringExtra("artist");
            }
            currentPlaying = intent.getBooleanExtra("playing", currentPlaying);
            currentPosMs = intent.getLongExtra("posMs", currentPosMs);
            currentDurationMs = intent.getLongExtra("durationMs", currentDurationMs);
        }

        if (currentPlaying && audioManager != null && focusRequest != null && Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            audioManager.requestAudioFocus(focusRequest);
        }

        updateSession();
        Notification notification = buildNotification();
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            startForeground(NOTIFICATION_ID, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK);
        } else {
            startForeground(NOTIFICATION_ID, notification);
        }

        return START_STICKY;
    }

    private void updateSession() {
        if (mediaSession == null) {
            return;
        }
        MediaMetadata.Builder meta = new MediaMetadata.Builder()
                .putString(MediaMetadata.METADATA_KEY_TITLE, currentTitle.isEmpty() ? "Dan Music" : currentTitle)
                .putString(MediaMetadata.METADATA_KEY_ARTIST, currentArtist);
        if (currentDurationMs > 0) {
            meta.putLong(MediaMetadata.METADATA_KEY_DURATION, currentDurationMs);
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

        Intent launchIntent = getPackageManager().getLaunchIntentForPackage(getPackageName());
        PendingIntent contentIntent = launchIntent != null
                ? PendingIntent.getActivity(this, 0, launchIntent, PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_IMMUTABLE)
                : null;

        int toggleIcon = currentPlaying ? android.R.drawable.ic_media_pause : android.R.drawable.ic_media_play;
        String toggleLabel = currentPlaying ? "Pause" : "Play";

        Notification.Builder builder = Build.VERSION.SDK_INT >= Build.VERSION_CODES.O
                ? new Notification.Builder(this, CHANNEL_ID)
                : new Notification.Builder(this);

        builder.setContentTitle(currentTitle.isEmpty() ? "Dan Music" : currentTitle)
                .setContentText(currentArtist)
                .setSmallIcon(android.R.drawable.ic_media_play)
                .setOngoing(currentPlaying)
                .setOnlyAlertOnce(true)
                .addAction(new Notification.Action.Builder(android.R.drawable.ic_media_previous, "Previous", prevIntent).build())
                .addAction(new Notification.Action.Builder(toggleIcon, toggleLabel, toggleIntent).build())
                .addAction(new Notification.Action.Builder(android.R.drawable.ic_media_next, "Next", nextIntent).build())
                .setStyle(new Notification.MediaStyle()
                        .setMediaSession(mediaSession.getSessionToken())
                        .setShowActionsInCompactView(0, 1, 2));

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
            channel.setDescription("YouTube Music playback controls");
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
