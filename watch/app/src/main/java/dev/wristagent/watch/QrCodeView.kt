package dev.wristagent.watch

import android.content.Context
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import android.util.AttributeSet
import android.view.View
import kotlin.math.floor
import kotlin.math.min

/**
 * Renders a razor-sharp high-contrast QR code matrix (`List<String>` of '1'/'0' rows)
 * with a standard 4-module white quiet zone for instant phone camera scanning.
 */
class QrCodeView @JvmOverloads constructor(
    context: Context,
    attrs: AttributeSet? = null
) : View(context, attrs) {

    private var rows: List<String> = emptyList()
    private val darkPaint = Paint().apply {
        color = Color.BLACK
        style = Paint.Style.FILL
        isAntiAlias = false
    }

    fun setQrRows(newRows: List<String>) {
        rows = newRows
        invalidate()
    }

    override fun onDraw(canvas: Canvas) {
        super.onDraw(canvas)
        canvas.drawColor(Color.WHITE)
        val n = rows.size
        if (n == 0) return

        val quiet = 4
        val totalModules = n + quiet * 2
        val side = min(width, height).toFloat()
        val cell = floor(side / totalModules).coerceAtLeast(1f)
        val boardPx = cell * totalModules
        val ox = (width - boardPx) * 0.5f + quiet * cell
        val oy = (height - boardPx) * 0.5f + quiet * cell

        for (r in 0 until n) {
            val line = rows[r]
            val len = min(line.length, n)
            for (c in 0 until len) {
                if (line[c] == '1') {
                    val left = ox + c * cell
                    val top = oy + r * cell
                    canvas.drawRect(left, top, left + cell, top + cell, darkPaint)
                }
            }
        }
    }
}
