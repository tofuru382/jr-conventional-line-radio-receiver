package io.jrradio.receiver

import android.content.Context
import android.media.AudioAttributes
import android.media.AudioFocusRequest
import android.media.AudioManager

/**
 * The audio focus of the monitor audio, for ui/app.js (which plays it through
 * Web Audio and asks through [MainActivity.Bridge.audioRoute]): a phone call
 * pauses listening until it ends. Nothing else mutes it; only the page's mute
 * button does (unplugged headphones and other apps playing leave it on).
 *
 * The page reads the state rather than callbacks: its scripts may run late in
 * the background.
 */
object AudioRoute {
  @Volatile private var focus = "none"

  private var listening = false
  private var request: AudioFocusRequest? = null

  private val focusChange =
    AudioManager.OnAudioFocusChangeListener { change ->
      focus =
        when (change) {
          AudioManager.AUDIOFOCUS_GAIN -> "held"
          AudioManager.AUDIOFOCUS_LOSS -> "lost"
          AudioManager.AUDIOFOCUS_LOSS_TRANSIENT -> "transient"
          // Ducking: notifications and navigation prompts; keep playing.
          AudioManager.AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK -> "held"
          else -> focus
        }
    }

  /** Called by the page when "listen" changes while receiving. */
  @Synchronized
  fun setListening(context: Context, on: Boolean) {
    if (on == listening) return
    listening = on
    val audio = context.getSystemService(Context.AUDIO_SERVICE) as AudioManager
    // minSdk is 26: AudioFocusRequest is always available.
    if (on) {
      val attributes =
        AudioAttributes.Builder()
          .setUsage(AudioAttributes.USAGE_MEDIA)
          .setContentType(AudioAttributes.CONTENT_TYPE_SPEECH)
          .build()
      val next =
        AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
          .setAudioAttributes(attributes)
          .setOnAudioFocusChangeListener(focusChange)
          .setWillPauseWhenDucked(false)
          .build()
      request = next
      focus =
        if (audio.requestAudioFocus(next) == AudioManager.AUDIOFOCUS_REQUEST_GRANTED) "held"
        else "transient"
    } else {
      request?.let { audio.abandonAudioFocusRequest(it) }
      request = null
      focus = "none"
    }
  }

  /**
   * The page's own recording player took the focus (it plays in the same
   * WebView, which Android treats like another app): take it back once that
   * playback stopped, so a phone call later still pauses the live audio.
   */
  @Synchronized
  fun reclaim(context: Context) {
    val held = request ?: return
    if (!listening || focus == "held") return
    val audio = context.getSystemService(Context.AUDIO_SERVICE) as AudioManager
    focus =
      if (audio.requestAudioFocus(held) == AudioManager.AUDIOFOCUS_REQUEST_GRANTED) "held"
      else "transient"
  }

  /** Reception ended: give the audio back. */
  @Synchronized
  fun release(context: Context) {
    setListening(context, false)
  }

  /** {"focus":"held|lost|transient|none"} */
  fun state(): String = """{"focus":"$focus"}"""
}
