package app.quicdrop

import android.os.Handler
import android.os.Looper
import android.service.quicksettings.Tile
import android.service.quicksettings.TileService

/** A Quick Settings tile that turns the receiver on and off. */
class ReceiverTile : TileService() {
    override fun onStartListening() = update()

    override fun onClick() {
        if (ReceiverService.running) ReceiverService.stop(this) else ReceiverService.start(this)
        Handler(Looper.getMainLooper()).postDelayed({ update() }, 700)
    }

    private fun update() {
        val tile = qsTile ?: return
        tile.state = if (ReceiverService.running) Tile.STATE_ACTIVE else Tile.STATE_INACTIVE
        tile.label = "QuicDrop"
        tile.subtitle = if (ReceiverService.running) "Receiving" else "Off"
        tile.updateTile()
    }
}
