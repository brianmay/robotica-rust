//! Audio player service

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

use robotica_common::{
    mqtt::{Json, QoS, Retain},
    robotica::{
        audio::{AudioCommand, State},
        commands::Command,
        entities::{AnyId, IdWithRoom},
        lights::LightCommand,
        message::{Message, MessagePriority},
        switch::{DeviceAction, DevicePower},
    },
};
use robotica_tokio::{
    pipes::{stateful, stateless, Subscriber, Subscription},
    services::{
        mqtt::{self, MqttTx, Subscriptions},
        persistent_state::PersistentStateDatabase,
    },
    spawn,
};
use serde::Deserialize;
use tokio::{select, sync::mpsc};
use tracing::{error, info};

use crate::{
    command::{self, ErrorKind},
    partial_command::{self, PartialLine},
    ui::ScreenCommand,
};

#[derive(Deserialize)]
pub struct ProgramsConfig {
    init: Vec<String>,
    set_volume: Vec<String>,
    pre_say: Vec<String>,
    say: Vec<String>,
    play_sound: Vec<String>,
    mpc: Vec<String>,
}

#[derive(Deserialize)]
pub struct Config {
    programs: ProgramsConfig,
    audio_id: IdWithRoom,
    messages_enabled_id: IdWithRoom,
    targets: HashMap<String, IdWithRoom>,
    sound_path: PathBuf,
}

#[derive()]
pub struct LoadedProgramsConfig {
    init: PartialLine,
    set_volume: PartialLine,
    pre_say: PartialLine,
    say: PartialLine,
    play_sound: PartialLine,
    mpc: PartialLine,
}

#[derive()]
pub struct LoadedConfig {
    programs: LoadedProgramsConfig,
    audio_id: IdWithRoom,
    messages_enabled_id: IdWithRoom,
    targets: HashMap<String, IdWithRoom>,
    #[allow(dead_code)]
    sound_path: PathBuf,
}

impl TryFrom<Config> for LoadedConfig {
    type Error = partial_command::Error;

    fn try_from(config: Config) -> Result<Self, Self::Error> {
        let programs = LoadedProgramsConfig {
            init: PartialLine::new(config.programs.init)?,
            set_volume: PartialLine::new(config.programs.set_volume)?,
            pre_say: PartialLine::new(config.programs.pre_say)?,
            say: PartialLine::new(config.programs.say)?,
            play_sound: PartialLine::new(config.programs.play_sound)?,
            mpc: PartialLine::new(config.programs.mpc)?,
        };
        Ok(Self {
            programs,
            audio_id: config.audio_id,
            messages_enabled_id: config.messages_enabled_id,
            targets: config.targets,
            sound_path: config.sound_path,
        })
    }
}

pub fn run(
    tx_screen_command: mpsc::Sender<ScreenCommand>,
    subscriptions: &mut Subscriptions,
    mqtt: MqttTx,
    database: &PersistentStateDatabase,
    config: Arc<LoadedConfig>,
) {
    let audio_command_topic = config.audio_id.get_command_topic("");
    let audio_state_topic = config.audio_id.get_state_topic("status");

    let messages_enabled_command_topic = config.messages_enabled_id.get_command_topic("");
    let messages_enabled_state_topic = config.messages_enabled_id.get_state_topic("power");

    let command_rx: stateless::Receiver<Json<Command>> =
        subscriptions.subscribe_into_stateless(audio_command_topic);

    let messages_enabled_rx: stateless::Receiver<Json<Command>> =
        subscriptions.subscribe_into_stateless(messages_enabled_command_topic);

    let psr = database.for_name::<State>(&config.audio_id, "audio");
    let state = psr.load().unwrap_or_default();

    let (state_tx, state_rx) = stateful::create_pipe("audio_state");
    state_rx
        .clone()
        .send_to_mqtt_json(&mqtt, audio_state_topic, &mqtt::SendOptions::default());

    let (power_tx, power_rx) = stateful::create_pipe("audio_messages_enabled");
    power_rx.send_to_mqtt_string(
        &mqtt,
        messages_enabled_state_topic,
        &mqtt::SendOptions::default(),
    );

    let (message_tx, message_rx) = mpsc::channel(MESSAGE_QUEUE_SIZE);
    let (message_error_tx, message_error_rx) = mpsc::channel(MESSAGE_QUEUE_SIZE);

    let player_config = config.clone();
    let message_playing = Arc::new(AtomicBool::new(false));
    let player_message_playing = message_playing.clone();

    // Messages are played by a separate task so that saying a message
    // doesn't block music and volume state changes.
    spawn(async move {
        play_messages(
            message_rx,
            state_rx,
            player_config,
            mqtt,
            tx_screen_command,
            player_message_playing,
            message_error_tx,
        )
        .await;
    });

    spawn(async move {
        watch_audio(
            command_rx,
            messages_enabled_rx,
            state,
            config,
            state_tx,
            power_tx,
            message_tx,
            message_playing,
            message_error_rx,
            psr,
        )
        .await;
    });
}

/// How many messages can be waiting to be played.
const MESSAGE_QUEUE_SIZE: usize = 10;

#[allow(clippy::too_many_arguments)]
async fn watch_audio(
    command_rx: stateless::Receiver<Json<Command>>,
    messages_enabled_rx: stateless::Receiver<Json<Command>>,
    mut state: State,
    config: Arc<LoadedConfig>,
    state_tx: stateful::Sender<State>,
    power_tx: stateful::Sender<DevicePower>,
    message_tx: mpsc::Sender<Message>,
    message_playing: Arc<AtomicBool>,
    mut message_error_rx: mpsc::Receiver<String>,
    psr: robotica_tokio::services::persistent_state::PersistentStateRow<State>,
) {
    let mut command_s = command_rx.subscribe().await;
    let mut messages_enabled_s = messages_enabled_rx.subscribe().await;

    init_all(&state, &config).await.unwrap_or_else(|err| {
        state.error = Some(err);
        state.play_list = None;
    });
    send_state(&state, &state_tx, &power_tx);

    loop {
        select! {
            Ok(Json(command)) = command_s.recv() => {
                match command {
                    Command::Audio(command) => {
                        state.error = None;
                        handle_audio_command(&mut state, &config, &message_playing, command)
                            .await;
                    }
                    // Queue the message for the player task, so that saying
                    // it doesn't block music and volume state changes.
                    Command::Message(message) => {
                        message_tx.try_send(message).unwrap_or_else(|err| {
                            error!("Failed to queue message for playback: {err}");
                        });
                    }
                    command => {
                        error!("Got unexpected audio command: {command:?}");
                        state.error = Some(format!("Unexpected command: {command:?}"));
                        state.play_list = None;
                    }
                }
                send_state(&state, &state_tx, &power_tx);
                psr.save(&state).unwrap_or_else(|e| {
                    error!("Failed to save state: {}", e);
                });
            }
            Ok(me) = messages_enabled_s.recv() => {
                match me {
                    Json(Command::Device(command)) => {
                        info!("Received messages_enabled command: {:?}", command);
                        state.messages_enabled = match command.action {
                            DeviceAction::TurnOn => true,
                            DeviceAction::TurnOff => false,
                        };
                    },
                    _ => {
                        error!("Invalid messages_enabled command, expected switch, got {:?}", me);
                    }
                }
                send_state(&state, &state_tx, &power_tx);
                psr.save(&state).unwrap_or_else(|e| {
                    error!("Failed to save state: {}", e);
                });
            }
            // Playing a message failed; record the error in the state.
            Some(e) = message_error_rx.recv() => {
                state.error = Some(e);
                state.play_list = None;
                send_state(&state, &state_tx, &power_tx);
                psr.save(&state).unwrap_or_else(|e| {
                    error!("Failed to save state: {}", e);
                });
            }
            else => break,
        }
    }
}

async fn init_all(state: &State, config: &LoadedConfig) -> Result<(), String> {
    init(&config.programs).await?;

    set_volume(state.volume.music, &config.programs).await?;
    if let Some(play_list) = &state.play_list {
        play_music(play_list, &config.programs).await?;
    } else {
        stop_music(&config.programs).await?;
    }
    Ok(())
}

fn send_state(
    state: &State,
    state_tx: &stateful::Sender<State>,
    power_tx: &stateful::Sender<DevicePower>,
) {
    state_tx.try_send(state.clone());
    let status = if state.messages_enabled {
        DevicePower::On
    } else {
        DevicePower::Off
    };
    power_tx.try_send(status);
}

async fn handle_audio_command(
    state: &mut State,
    config: &LoadedConfig,
    message_playing: &AtomicBool,
    command: AudioCommand,
) {
    // Update the state from the command immediately, so the UI
    // reflects the new state even while a message is playing.
    let music_volume = command.volume.as_ref().and_then(|v| v.music);
    let message_volume = command.volume.as_ref().and_then(|v| v.message);

    if let Some(music_volume) = music_volume {
        state.volume.music = music_volume;
    }

    if let Some(message_volume) = message_volume {
        state.volume.message = message_volume;
    }

    if let Some(music) = &command.music {
        state.play_list.clone_from(&music.play_list);
    }

    if message_playing.load(Ordering::SeqCst) {
        // Running the music actions now would interfere with the
        // message. The player task makes the music match the state
        // when the message finishes.
        info!("Deferring audio command while a message is playing: {command:?}");
        return;
    }

    process_audio_command(state, config, command)
        .await
        .unwrap_or_else(|e| {
            state.error = Some(e);
            state.play_list = None;
        });
}

async fn process_audio_command(
    state: &mut State,
    config: &LoadedConfig,
    command: AudioCommand,
) -> Result<(), String> {
    info!("Processing command: {:?}", command);

    // A volume failure is recorded in the state, but doesn't stop the
    // music actions from running.
    set_volume(state.volume.music, &config.programs)
        .await
        .unwrap_or_else(|e| {
            state.error = Some(e);
            state.play_list = None;
        });

    if let Some(music) = &command.music {
        if let Some(play_list) = &music.play_list {
            play_music(play_list, &config.programs).await?;
        }

        if music.stop == Some(true) {
            stop_music(&config.programs).await?;
        }
    }

    Ok(())
}

/// Play each message from the queue, one at a time.
///
/// While a message is playing, `message_playing` is set, telling the
/// state loop to defer the music actions of audio commands so they
/// don't interfere with the message.
async fn play_messages(
    mut message_rx: mpsc::Receiver<Message>,
    state_rx: stateful::Receiver<State>,
    config: Arc<LoadedConfig>,
    mqtt: MqttTx,
    tx_screen_command: mpsc::Sender<ScreenCommand>,
    message_playing: Arc<AtomicBool>,
    message_error_tx: mpsc::Sender<String>,
) {
    while let Some(message) = message_rx.recv().await {
        message_playing.store(true, Ordering::SeqCst);
        let result = play_message(&message, &state_rx, &config, &mqtt, &tx_screen_command).await;
        message_playing.store(false, Ordering::SeqCst);

        result.unwrap_or_else(|e| {
            // Report the error to the state loop so it can be
            // recorded in the audio state.
            message_error_tx
                .try_send(e)
                .unwrap_or_else(|err| error!("Failed to report message error: {err}"));
        });
    }
}

/// Play a message: say it over the speakers and show it on the screen.
async fn play_message(
    message: &Message,
    state_rx: &stateful::Receiver<State>,
    config: &LoadedConfig,
    mqtt: &MqttTx,
    tx_screen_command: &mpsc::Sender<ScreenCommand>,
) -> Result<(), String> {
    info!("Playing message: {:?}", message);

    let state = get_state(state_rx).await;
    let play_list_at_start = state.play_list.clone();
    let should_say = message.should_play(chrono::Local::now(), state.messages_enabled);

    // Pause the music while we speak. From here on, whatever goes
    // wrong, we are responsible for restoring the music.
    let music_was_playing = if should_say {
        pause_music_if_playing(&config.programs).await?
    } else {
        false
    };

    let say_result = say_message(
        message,
        should_say,
        state.volume.message,
        config,
        mqtt,
        tx_screen_command,
    )
    .await;

    // Restore the music even if saying the message failed.
    let restore_result =
        restore_music(state_rx, config, play_list_at_start, music_was_playing).await;

    match (say_result, restore_result) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(say_err), Ok(())) => Err(say_err),
        (Ok(()), Err(restore_err)) => Err(restore_err),
        (Err(say_err), Err(restore_err)) => Err(format!("{say_err}; {restore_err}")),
    }
}

/// Say a message over the speakers and show it on the screen.
///
/// This is the part of playing a message that runs while the music is
/// paused; if it fails, the caller still restores the music.
async fn say_message(
    message: &Message,
    should_say: bool,
    message_volume: u8,
    config: &LoadedConfig,
    mqtt: &MqttTx,
    tx_screen_command: &mpsc::Sender<ScreenCommand>,
) -> Result<(), String> {
    if should_say {
        pre_say(message, &config.programs).await?;
    }

    // Display the message on the screen, even if we won't say it.
    tx_screen_command
        .try_send(ScreenCommand::Message(message.clone()))
        .unwrap_or_else(|err| {
            error!("Failed to send message to screen: {err}");
        });

    if should_flash_lights(message) {
        flash_the_lights(config, mqtt);
    }

    if should_say {
        set_volume(message_volume, &config.programs).await?;
        say(message, &config.programs).await?;
    }

    Ok(())
}

/// Restore the music after a message has played: set the music volume
/// and make the music match the state, which an audio command may have
/// changed while the message was playing.
async fn restore_music(
    state_rx: &stateful::Receiver<State>,
    config: &LoadedConfig,
    play_list_at_start: Option<String>,
    music_was_playing: bool,
) -> Result<(), String> {
    let state = get_state(state_rx).await;
    set_volume(state.volume.music, &config.programs).await?;
    if state.play_list != play_list_at_start {
        // The user changed the music while we were speaking; play what
        // the state now asks for.
        match &state.play_list {
            Some(play_list) => play_music(play_list, &config.programs).await?,
            None => stop_music(&config.programs).await?,
        }
    } else if music_was_playing && state.play_list.is_some() {
        // Nothing changed; resume the music where it left off.
        music_resume(&config.programs).await?;
    }

    Ok(())
}

/// Get the latest audio state, or the default state if the pipe is closed.
async fn get_state(state_rx: &stateful::Receiver<State>) -> State {
    state_rx.get().await.unwrap_or_default()
}

const fn should_flash_lights(message: &Message) -> bool {
    matches!(
        message.priority,
        MessagePriority::Emergency | MessagePriority::Important | MessagePriority::Error
    )
}

fn flash_the_lights(config: &LoadedConfig, mqtt: &MqttTx) {
    let Some(target) = config.targets.get("light") else {
        error!("Target \"light\" not found");
        return;
    };

    let topic = target.get_command_topic("");
    mqtt.try_serialize_send(
        &topic,
        &Json(Command::Light(LightCommand::Flash)),
        Retain::NoRetain,
        QoS::ExactlyOnce,
    );
}

async fn set_volume(volume: u8, programs: &LoadedProgramsConfig) -> Result<(), String> {
    let cl = programs.set_volume.to_line_with_arg(format!("{volume}%"));
    if let Err(err) = cl.run().await {
        error!("Failed to set volume: {err}");
        return Err(format!("Failed to set volume: {err}"));
    }

    Ok(())
}

/// Pause the music if it is playing.
///
/// Returns true if the music was playing (and is now paused).
async fn pause_music_if_playing(programs: &LoadedProgramsConfig) -> Result<bool, String> {
    let cl = programs.mpc.to_line_with_arg("pause-if-playing");
    match cl.run().await {
        Ok(_output) => Ok(true),
        Err(err)
            if matches!(
                &*err,
                command::Error {
                    kind: ErrorKind::BadExitCode { .. },
                    ..
                }
            ) =>
        {
            Ok(false)
        }
        Err(err) => {
            error!("Failed to get mpc status: {err}");
            Err(format!("Failed to get mpc status: {err}"))
        }
    }
}

async fn music_resume(programs: &LoadedProgramsConfig) -> Result<(), String> {
    let cl = programs.mpc.to_line_with_arg("play");
    if let Err(err) = cl.run().await {
        error!("Failed to resume music: {err}");
        return Err(format!("Failed to resume music: {err}"));
    }
    Ok(())
}

#[allow(dead_code)]
async fn play_sound(
    sound: &str,
    programs: &LoadedProgramsConfig,
    sound_path: &Path,
) -> Result<(), String> {
    let path = Path::new(sound)
        .file_name()
        .ok_or_else(|| format!("Failed to get file name from sound path: {sound}"))?;

    let path = sound_path.join(path).as_os_str().to_owned();
    let cl = programs.play_sound.to_line_with_arg(path);

    if let Err(err) = cl.run().await {
        error!("Failed to play sound: {err}");
        return Err(format!("Failed to play sound: {err}"));
    }
    Ok(())
}

async fn pre_say(message: &Message, programs: &LoadedProgramsConfig) -> Result<(), String> {
    let cl = programs
        .pre_say
        .to_line_with_args([message.priority.to_string(), message.body.clone()]);
    if let Err(err) = cl.run().await {
        error!("Failed to pre say message: {err}");
        return Err(format!("Failed to pre say message: {err}"));
    }
    Ok(())
}

async fn say(message: &Message, programs: &LoadedProgramsConfig) -> Result<(), String> {
    let cl = programs
        .say
        .to_line_with_args([message.priority.to_string(), message.body.clone()]);
    if let Err(err) = cl.run().await {
        error!("Failed to say message: {err}");
        return Err(format!("Failed to say message: {err}"));
    }
    Ok(())
}

async fn play_music(play_list: &str, programs: &LoadedProgramsConfig) -> Result<(), String> {
    let cl_list = vec![
        programs.mpc.to_line_with_arg("clear"),
        programs.mpc.to_line_with_args(["load", play_list]),
        programs.mpc.to_line_with_arg("play"),
    ];

    for cl in cl_list {
        if let Err(err) = cl.run().await {
            error!("Failed to play music: {err}");
            return Err(format!("Failed to play music: {err}"));
        }
    }

    Ok(())
}

async fn stop_music(programs: &LoadedProgramsConfig) -> Result<(), String> {
    let cl = programs.mpc.to_line_with_arg("stop");
    if let Err(err) = cl.run().await {
        error!("Failed to stop music: {err}");
        return Err(format!("Failed to stop music: {err}"));
    }
    Ok(())
}

async fn init(programs: &LoadedProgramsConfig) -> Result<(), String> {
    let cl = programs.init.to_line();
    if let Err(err) = cl.run().await {
        error!("Failed to init music: {err}");
        return Err(format!("Failed to init music: {err}"));
    }
    Ok(())
}
