package io.jrradio.receiver

import android.Manifest
import android.annotation.SuppressLint
import android.content.Intent
import android.content.pm.PackageManager
import android.hardware.usb.UsbManager
import android.graphics.Color
import android.os.Build
import android.os.Bundle
import android.view.View
import android.webkit.JavascriptInterface
import android.webkit.WebView
import androidx.activity.OnBackPressedCallback
import androidx.activity.SystemBarStyle
import androidx.activity.enableEdgeToEdge
import androidx.core.content.ContextCompat
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat

class MainActivity : TauriActivity() {
  // Black like the TIMS header and status bar in ui/style.css, so the system
  // bar insets blend with them.
  private val background = Color.parseColor("#000000")

  // While receiving, Back sends the app to the background instead of closing
  // the window (which would stop reception).
  private val keepReceivingOnBack =
    object : OnBackPressedCallback(false) {
      override fun handleOnBackPressed() {
        moveTaskToBack(true)
      }
    }

  override fun onCreate(savedInstanceState: Bundle?) {
    enableEdgeToEdge(
      statusBarStyle = SystemBarStyle.dark(background),
      navigationBarStyle = SystemBarStyle.dark(background),
    )
    super.onCreate(savedInstanceState)
    // Left by versions that kept a connection log and noted killed runs.
    for (name in listOf("android-connection.log", "android-connection.prev.log")) java.io.File(filesDir, name).delete()
    getSharedPreferences("background", MODE_PRIVATE).edit().clear().apply()
    UsbDongle.watch(this)
    window.decorView.setBackgroundColor(background)
    // Android 15+ always draws apps edge to edge. Keep the WebView clear of the
    // status bar, navigation bar, display cutout and on-screen keyboard.
    val content = findViewById<View>(android.R.id.content)
    ViewCompat.setOnApplyWindowInsetsListener(content) { view, insets ->
      val bars =
        insets.getInsets(
          WindowInsetsCompat.Type.systemBars() or
            WindowInsetsCompat.Type.displayCutout() or
            WindowInsetsCompat.Type.ime(),
        )
      view.setPadding(bars.left, bars.top, bars.right, bars.bottom)
      WindowInsetsCompat.CONSUMED
    }
    onBackPressedDispatcher.addCallback(this, keepReceivingOnBack)
    handleUsbAttach(intent)
  }

  // A dongle plugged in (again). With "use by default" chosen, Android grants
  // USB access here, which lets the built-in driver recover from a USB drop.
  override fun onNewIntent(intent: Intent) {
    super.onNewIntent(intent)
    handleUsbAttach(intent)
  }

  private fun handleUsbAttach(intent: Intent?) {
    if (intent?.action == UsbManager.ACTION_USB_DEVICE_ATTACHED && UsbDongle.sessionWantsDevice()) {
      UsbDongle.request(this)
    }
  }

  @SuppressLint("JavascriptInterface")
  override fun onWebViewCreate(webView: WebView) {
    // Only the app's own bundled page is ever loaded in this WebView.
    webView.addJavascriptInterface(Bridge(), "JrAndroid")
  }

  inner class Bridge {
    /** Called by ui/app.js whenever reception starts or ends. */
    @JavascriptInterface
    fun setReceiving(receiving: Boolean) {
      runOnUiThread {
        keepReceivingOnBack.isEnabled = receiving
        if (receiving) {
          requestNotificationPermission()
          ReceiverService.start(this@MainActivity)
        } else {
          ReceiverService.stop(this@MainActivity)
          UsbDongle.close()
        }
      }
    }

    /**
     * Built-in driver: find the dongle, ask for USB access if needed and hand
     * it to the receiver. Returns "ok", "asking", "none", "other:N" or "busy"
     * (see [UsbDongle.request]).
     */
    @JavascriptInterface
    fun requestUsb(): String = UsbDongle.request(this@MainActivity, user = true)

    /** Reception did not start after [requestUsb]: let go of the dongle. */
    @JavascriptInterface
    fun releaseUsb() = UsbDongle.close()

    /** "Listen" turned on or off while receiving: audio focus, media session. */
    @JavascriptInterface
    fun setListening(on: Boolean) {
      runOnUiThread { AudioRoute.setListening(this@MainActivity, on) }
    }

    /** The page's recording player stopped: take the audio focus back (see [AudioRoute.reclaim]). */
    @JavascriptInterface
    fun reclaimAudioFocus() {
      runOnUiThread { AudioRoute.reclaim(this@MainActivity) }
    }

    /** The audio focus, so a phone call pauses the live audio (see [AudioRoute.state]). */
    @JavascriptInterface fun audioRoute(): String = AudioRoute.state()

    /**
     * A finished recording folder: index its files so music and file apps
     * show them at once (files written by path are not in MediaStore yet).
     */
    @JavascriptInterface
    fun scanRecordings(path: String) {
      val files =
        java.io.File(path).listFiles()?.filter { it.isFile }?.map { it.absolutePath }?.toTypedArray()
          ?: return
      if (files.isNotEmpty()) android.media.MediaScannerConnection.scanFile(this@MainActivity, files, null, null)
    }

    /** The notification's band map layout (see [NativeBand.layout]). */
    @JavascriptInterface
    fun setBandLayout(json: String) {
      NativeBand.layout = json
    }

    /**
     * RTL-TCP: on Android 17+ connections to the local network need
     * ACCESS_LOCAL_NETWORK. Returns "ok" (granted, or not needed), "asking"
     * (the system dialog is open now) or "denied" (turned down: only the app's
     * settings can grant it).
     */
    @JavascriptInterface
    fun requestLocalNetwork(): String {
      if (Build.VERSION.SDK_INT < 37) return "ok"
      if (ContextCompat.checkSelfPermission(this@MainActivity, LOCAL_NETWORK) == PackageManager.PERMISSION_GRANTED) {
        return "ok"
      }
      val prefs = getSharedPreferences("permissions", MODE_PRIVATE)
      if (prefs.getBoolean("localNetworkAsked", false) && !shouldShowRequestPermissionRationale(LOCAL_NETWORK)) {
        return "denied"
      }
      prefs.edit().putBoolean("localNetworkAsked", true).apply()
      runOnUiThread { requestPermissions(arrayOf(LOCAL_NETWORK)) {} }
      return "asking"
    }

    /** Whether the phone sees the dongle on USB right now. */
    @JavascriptInterface fun usbAttached(): Boolean = UsbDongle.find(this@MainActivity) != null
  }

  private companion object {
    const val LOCAL_NETWORK = "android.permission.ACCESS_LOCAL_NETWORK"
  }

  private fun requestNotificationPermission() {
    if (
      Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
        ContextCompat.checkSelfPermission(this, Manifest.permission.POST_NOTIFICATIONS) !=
          PackageManager.PERMISSION_GRANTED
    ) {
      // Without it the service still runs; only its notification is hidden.
      requestPermissions(arrayOf(Manifest.permission.POST_NOTIFICATIONS)) {}
    }
  }
}
