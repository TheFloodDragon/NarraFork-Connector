package dev.narrafork.connector

import android.app.Activity
import android.app.AlertDialog
import android.content.res.ColorStateList
import android.content.res.Configuration
import android.graphics.Color
import android.graphics.Typeface
import android.os.Build
import android.text.InputFilter
import android.text.InputType
import android.util.TypedValue
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.view.WindowManager
import android.widget.*
import java.util.Locale

internal class NativeUi(val a: Activity) {
    var language = "system"
    var theme = "system"

    fun t(cn: String, en: String) =
        if (
            language == "zh" ||
                language.startsWith("zh-") ||
                (language == "system" && Locale.getDefault().language == "zh")
        )
            cn
        else en

    private val dark
        get() =
            theme == "dark" ||
                (theme == "system" &&
                    a.resources.configuration.uiMode and Configuration.UI_MODE_NIGHT_MASK ==
                        Configuration.UI_MODE_NIGHT_YES)

    val paper
        get() = color("#F8FAF9", "#182226")

    val ink
        get() = color("#172E39", "#ECF3F2")

    val quiet
        get() = color("#4B6269", "#B3C4C4")

    val accent
        get() = color("#176966", "#96DBCF")

    val line
        get() = color("#C8D7D6", "#435856")

    val tint
        get() = color("#DDEBE6", "#29433D")

    private fun color(light: String, night: String) = Color.parseColor(if (dark) night else light)

    fun dp(n: Int) = (a.resources.displayMetrics.density * n + 0.5f).toInt()

    fun column() = LinearLayout(a).apply { orientation = LinearLayout.VERTICAL }

    fun row() =
        LinearLayout(a).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
        }

    fun text(s: String, size: Int = 15, bold: Boolean = false, muted: Boolean = false) =
        TextView(a).apply {
            text = s
            setTextSize(TypedValue.COMPLEX_UNIT_SP, size.toFloat())
            setTextColor(if (muted) quiet else ink)
            if (bold) typeface = Typeface.create("sans-serif-medium", Typeface.NORMAL)
            setPadding(0, dp(3), 0, dp(3))
            gravity = Gravity.START
        }

    fun transportWarning(url: String) =
        if (MountPolicy.networkUri(url)?.scheme.equals("http", true))
            text(
                t(
                    "HTTP 明文连接：账号和内容可能被读取或修改。",
                    "Unencrypted HTTP: account data and content may be read or changed.",
                ),
                14,
                false,
                true,
            )
        else null

    fun heading(s: String) =
        text(s, 23, true).apply { if (Build.VERSION.SDK_INT >= 28) isAccessibilityHeading = true }

    fun button(s: String, tap: () -> Unit) =
        Button(a, null, android.R.attr.borderlessButtonStyle).apply {
            text = s
            isAllCaps = false
            setTextColor(accent)
            minHeight = dp(48)
            minimumWidth = 0
            minWidth = 0
            gravity = Gravity.CENTER
            setPadding(dp(12), 0, dp(12), 0)
            setOnClickListener { tap() }
        }

    fun icon(id: Int, label: String, tap: () -> Unit) =
        ImageButton(a, null, android.R.attr.borderlessButtonStyle).apply {
            setImageResource(id)
            imageTintList = ColorStateList.valueOf(accent)
            contentDescription = label
            tooltipText = label
            layoutParams = LinearLayout.LayoutParams(dp(48), dp(48))
            setPadding(dp(12), dp(12), dp(12), dp(12))
            setOnClickListener { tap() }
        }

    fun stretch(v: View) {
        v.layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
    }

    fun rule(p: LinearLayout) {
        p.addView(View(a).apply { setBackgroundColor(line) }, -1, dp(1))
    }

    fun page(p: LinearLayout): LinearLayout {
        val inner = column().apply { setPadding(dp(18), dp(12), dp(18), dp(18)) }
        val scroll =
            ScrollView(a).apply {
                isFillViewport = true
                isSaveEnabled = false
                addView(inner)
            }
        p.addView(scroll, LinearLayout.LayoutParams(-1, 0, 1f))
        return inner
    }

    fun field(
        hint: String,
        value: String = "",
        type: Int = InputType.TYPE_CLASS_TEXT,
        max: Int = 256,
    ) =
        EditText(a).apply {
            inputType = type
            isSingleLine = true
            this.hint = hint
            setText(value)
            isSaveEnabled = false
            importantForAutofill = View.IMPORTANT_FOR_AUTOFILL_NO
            filters = arrayOf(InputFilter.LengthFilter(max))
        }

    fun confirm(title: String, body: String, yes: String, act: () -> Unit) =
        dialog(
            AlertDialog.Builder(a)
                .setTitle(title)
                .setMessage(body)
                .setPositiveButton(yes) { _, _ -> act() }
                .setNegativeButton(android.R.string.cancel, null)
        )

    fun prompt(
        title: String,
        hint: String,
        value: String = "",
        type: Int = InputType.TYPE_CLASS_TEXT,
        max: Int = 256,
        act: (String) -> Unit,
    ) {
        val f = field(hint, value, type, max)
        val box =
            column().apply {
                setPadding(dp(22), dp(6), dp(22), 0)
                addView(f)
            }
        dialog(
            AlertDialog.Builder(a)
                .setTitle(title)
                .setView(box)
                .setNegativeButton(android.R.string.cancel, null)
                .setPositiveButton(android.R.string.ok) { _, _ -> act(f.text.toString().trim()) }
        )
    }

    fun dialog(b: AlertDialog.Builder): AlertDialog =
        b.create().also {
            it.window?.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
            it.show()
        }

    @Suppress("DEPRECATION")
    fun paintWindow() {
        a.window.statusBarColor = paper
        a.window.navigationBarColor = paper
        a.window.decorView.systemUiVisibility =
            if (dark) 0
            else View.SYSTEM_UI_FLAG_LIGHT_STATUS_BAR or View.SYSTEM_UI_FLAG_LIGHT_NAVIGATION_BAR
    }
}
