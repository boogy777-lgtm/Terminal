package com.boogy777.terminal;

import android.app.Activity;
import android.os.Bundle;
import android.view.Gravity;
import android.view.ViewGroup;
import android.widget.LinearLayout;
import android.widget.TextView;

public class MainActivity extends Activity {
    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);

        LinearLayout screen = new LinearLayout(this);
        screen.setOrientation(LinearLayout.VERTICAL);
        screen.setGravity(Gravity.CENTER);
        screen.setBackgroundColor(0xFFF8FAFC);
        screen.setPadding(32, 32, 32, 32);

        TextView greeting = new TextView(this);
        greeting.setText("Hello, World!");
        greeting.setTextColor(0xFF0F172A);
        greeting.setTextSize(32);
        greeting.setGravity(Gravity.CENTER);
        greeting.setTypeface(null, android.graphics.Typeface.BOLD);
        screen.addView(greeting, new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT,
                ViewGroup.LayoutParams.WRAP_CONTENT));

        TextView subtitle = new TextView(this);
        subtitle.setText("Terminal · Android");
        subtitle.setTextColor(0xFF64748B);
        subtitle.setTextSize(16);
        subtitle.setGravity(Gravity.CENTER);
        LinearLayout.LayoutParams subtitleParams = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT,
                ViewGroup.LayoutParams.WRAP_CONTENT);
        subtitleParams.topMargin = 12;
        screen.addView(subtitle, subtitleParams);

        setContentView(screen);
    }
}
