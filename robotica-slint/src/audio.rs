//! Audio player service

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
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
    state_rx.send_to_mqtt_json(&mqtt, audio_state_topic, &mqtt::SendOptions::default());

    let (power_tx, power_rx) = stateful::create_pipe("audio_messages_enabled");
    power_rx.send_to_mqtt_string(
        &mqtt,
        messages_enabled_state_topic,
        &mqtt::SendOptions::default(),
    );

    spawn(async move {
        watch_audio(
            command_rx,
            messages_enabled_rx,
            state,
            config,
            state_tx,
            power_tx,
            tx_screen_command,
            mqtt,
            psr,
        )
        .await;
    });
}

#[allow(clippy::too_many_arguments)]
async fn watch_audio(
    command_rx: stateless::Receiver<Json<Command>>,
    messages_enabled_rx: stateless::Receiver<Json<Command>>,
    mut state: State,
    config: Arc<LoadedConfig>,
    state_tx: stateful::Sender<State>,
    power_tx: stateful::Sender<DevicePower>,
    tx_screen_command: mpsc::Sender<ScreenCommand>,
    mqtt: MqttTx,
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
                        handle_audio_command(&mut state, &config, command).await;
                    }
                    Command::Message(message) => {
                        state.error = None;
                        handle_message(&tx_screen_command, &mut state, &config, &mqtt, &message)
                            .await;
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

async fn handle_audio_command(state: &mut State, config: &LoadedConfig, command: AudioCommand) {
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

async fn handle_message(
    tx_screen_command: &mpsc::Sender<ScreenCommand>,
    state: &mut State,
    config: &LoadedConfig,
    mqtt: &MqttTx,
    message: &Message,
) {
    process_message(tx_screen_command, state, config, mqtt, message)
        .await
        .unwrap_or_else(|e| {
            state.error = Some(e);
            state.play_list = None;
        });
}

async fn process_message(
    tx_screen_command: &mpsc::Sender<ScreenCommand>,
    state: &State,
    config: &LoadedConfig,
    mqtt: &MqttTx,
    message: &Message,
) -> Result<(), String> {
    info!("Processing message: {:?}", message);

    let should_say = message.should_play(chrono::Local::now(), state.messages_enabled);

    // Pause the music while we speak, resuming it afterwards.
    let music_was_playing = if should_say {
        is_music_paused(&config.programs).await?
    } else {
        false
    };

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
        set_volume(state.volume.message, &config.programs).await?;
        say(message, &config.programs).await?;
    }

    // Restore the music volume, resuming the music if we paused it.
    set_volume(state.volume.music, &config.programs).await?;
    if music_was_playing {
        music_resume(&config.programs).await?;
    }

    Ok(())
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

async fn is_music_paused(programs: &LoadedProgramsConfig) -> Result<bool, String> {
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
