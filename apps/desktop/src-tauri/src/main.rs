// Release builds are GUI-only: no console window.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod actions;
mod activity;
mod app;
mod archives;
mod backup;
mod browser;
mod clipboard;
mod colorpick;
mod commands;
mod events;
mod filesearch;
mod filetools;
mod focus;
mod folder_compare;
mod folder_rules;
mod game_mode;
mod goals;
mod graphics;
mod hardware;
mod i18n;
mod integrations;
mod launcher;
mod memory;
mod mini;
mod mobile;
mod mobile_mic;
mod modules;
mod monitor;
mod notes;
mod notifications;
mod notifier;
mod ocr;
mod organizer;
mod path_editor;
mod pdftools;
mod phone;
mod pipe_server;
mod qr;
mod quick;
mod recorder;
mod reminders;
mod rename;
mod settings_io;
mod shortcuts;
mod shots;
mod snippets;
mod startup;
mod state;
mod storage;
mod storage_cleanup;
mod storage_history;
mod storage_ops;
mod storage_tools;
mod subscriptions;
mod toast;
mod translate;
mod tray;
mod updater;
mod wheel;
mod windows;

fn main() {
    app::run();
}
