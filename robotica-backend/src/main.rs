//! Main entry point for the application.

#![warn(missing_docs)]
#![deny(clippy::pedantic)]
#![deny(clippy::nursery)]
#![deny(clippy::unwrap_used)]
#![deny(clippy::expect_used)]
#![allow(clippy::to_string_trait_impl)]

mod amber;
mod car;
mod config;
mod hdmi_matrix;
mod influxdb;
mod lights;
mod lint;
mod logging;
mod messages;
mod metrics;
mod monitor_location;
mod open_epaper_link;
mod reminders;
mod tesla;
mod ui;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use amber::car::ChargeRequest;
use amber::rules;
use anyhow::Result;
use chrono::{DateTime, Local, Utc};
use lights::{run_auto_light, run_split_light, Scene, SceneMap, SplitPowerColor};
use robotica_common::config::{reminder_command_topic, reminders_topic};
use robotica_common::mqtt::{Json, MqttMessage, Parsed, QoS, Retain};
use robotica_common::owntracks;
use robotica_common::robotica::commands::Command;
use robotica_common::robotica::entities::{AnyId, Id, IdWithRoom};
use robotica_common::robotica::lights::{LightCommand, PowerColor, PowerState, SceneName, State};
use robotica_common::robotica::message::Message;
use robotica_common::robotica::message::MessagePriority;
use robotica_common::robotica::reminder::ReminderCommand;
use robotica_common::robotica::tasks::{Payload, Task};
use robotica_common::scheduler::Importance;
use robotica_common::shelly;
use robotica_common::zigbee2mqtt::{Door, DoorState};
use robotica_tokio::devices::lifx::{DeviceConfig, DiscoverConfig};
use robotica_tokio::devices::occupancy::{self, OccupiedState};
use robotica_tokio::devices::presence_tracker::{is_any_presence_in_room, PresenceTrackerValue};
use robotica_tokio::devices::{fake_switch, lifx, presence_tracker};
use robotica_tokio::pipes::delays::DelayInputOptions;
use robotica_tokio::pipes::{stateful, stateless, Subscriber};
use robotica_tokio::scheduling::calendar::CalendarEntry;
use robotica_tokio::scheduling::executor::executor;
use robotica_tokio::scheduling::sequencer::Sequence;
use robotica_tokio::services::persistent_state::PersistentStateDatabase;
use robotica_tokio::spawn;
use tracing::{debug, error, info, instrument, span};

use crate::amber::water_heater;
use crate::lights::{auto_brightness_level, auto_light_color, auto_temperature_level};

use robotica_tokio::services::http;
use robotica_tokio::services::mqtt::{mqtt_channel, run_client, SendOptions, Subscriptions};
use robotica_tokio::services::mqtt::{MqttRx, MqttTx};

#[allow(unreachable_code)]
#[tokio::main]
async fn main() -> Result<()> {
    // `robotica-backend lint [config-file]` validates the configuration
    // and exits. Used at build time by the nix module to check the
    // configuration before the service is built.
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("lint") {
        return lint_command(&args[2..]);
    }

    color_backtrace::install();
    if let Err(e) = rustls::crypto::aws_lc_rs::default_provider().install_default() {
        eprintln!("Failed to install rustls crypto provider: {e:?}");
        std::process::exit(1);
    }
    let env = config::Environment::load().unwrap_or_else(|e| {
        panic!("Error loading environment: {e}");
    });

    let config = env.config().unwrap_or_else(|e| {
        panic!("Error loading config: {e}");
    });

    let _guard = logging::init_tracing_subscriber(&config.logging).unwrap_or_else(|e| {
        panic!("Error initializing tracing subscriber: {e}");
    });

    info!("Starting robotica-backend",);

    let (mqtt, mqtt_rx) = mqtt_channel();
    let subscriptions: Subscriptions = Subscriptions::new();
    let persistent_state_database = PersistentStateDatabase::new(&config.persistent_state)
        .unwrap_or_else(|e| {
            panic!("Error getting persistent state loader: {e}");
        });

    let state = InitState {
        subscriptions,
        mqtt,
        persistent_state_database,
    };

    let postgres = sqlx::postgres::PgPoolOptions::new()
        .max_connections(5)
        .connect(&config.database_url)
        .await?;

    sqlx::migrate!("../migrations").run(&postgres).await?;

    setup_pipes(state, mqtt_rx, config, postgres).await;

    loop {
        debug!("I haven't crashed yet!");
        tokio::time::sleep(std::time::Duration::from_mins(5)).await;
    }

    Ok(())
}

/// Run the `lint` subcommand: validate the configuration and exit.
///
/// The config file is taken from the first argument, falling back to the
/// `CONFIG_FILE` environment variable (like the backend itself does).
fn lint_command(args: &[String]) -> Result<()> {
    let environment = if let Some(config_file) = args.first() {
        config::Environment {
            config_file: std::path::PathBuf::from(config_file),
            secrets_file: std::env::var("SECRETS_FILE")
                .ok()
                .map(std::path::PathBuf::from),
            static_path: std::env::var("STATIC_PATH")
                .ok()
                .map(std::path::PathBuf::from),
            database_url: std::env::var("DATABASE_URL").ok(),
        }
    } else {
        config::Environment::load()
            .map_err(|e| anyhow::anyhow!("Error loading environment: {e}"))?
    };

    lint::lint(&environment)?;
    println!("Configuration OK");
    Ok(())
}

/// Global state for initialization.
pub struct InitState {
    /// Subscriptions to MQTT topics.
    pub subscriptions: Subscriptions,

    /// MQTT client.
    #[allow(dead_code)]
    pub mqtt: MqttTx,

    /// Persistent state database.
    pub persistent_state_database: PersistentStateDatabase,
}

#[allow(clippy::unnecessary_wraps)]
fn calendar_to_sequence(
    event: CalendarEntry,
    _timezone: Local,
    calendar_message_config: Option<&config::CalendarMessageConfig>,
) -> Option<Sequence> {
    let (start_time, end_time) = calendar_start_top_times(&event);

    let tasks = if event.is_all_day {
        vec![]
    } else if let Some(config) = calendar_message_config {
        let payload = Message::new(
            &config.message_label,
            &event.summary,
            MessagePriority::Info,
            config.audience.clone(),
        );
        vec![Task {
            title: config.message_title_format.replace("{}", &event.summary),
            payload: Payload::Command(Command::Message(payload)),
            qos: QoS::ExactlyOnce,
            retain: Retain::NoRetain,
            topics: [config.topic.clone()].to_vec(),
        }]
    } else {
        vec![]
    };

    Some(Sequence {
        title: event.summary.clone(),
        id: event.uid,
        importance: Importance::High,
        sequence_name: event.summary,
        start_time,
        end_time,
        latest_time: end_time,
        tasks,
        mark: None,
        if_cond: None,
        classifications: None,
        options: None,
        zero_time: true,
        repeat_number: 1,
        status: None,

        // These fields are set by executor.
        // It doesn't matter if we get then wrong here.
        // Insert dummy values for now.
        schedule_date: chrono::Utc::now().date_naive(),
        duration: Duration::ZERO,
    })
}

const fn calendar_start_top_times(
    event: &CalendarEntry,
) -> (chrono::DateTime<chrono::Utc>, chrono::DateTime<chrono::Utc>) {
    (event.start, event.end)
}

#[allow(clippy::too_many_lines)]
async fn setup_pipes(
    mut state: InitState,
    mqtt_rx: MqttRx,
    config: config::Config,
    postgres: sqlx::PgPool,
) {
    // Publish the UI configuration profiles retained, so that the web
    // frontend and wall panels pick them up on (re)connect.
    if let Some(ui_config) = &config.ui {
        ui_config
            .publish_profiles(&state.mqtt)
            .unwrap_or_else(|e| panic!("Invalid ui configuration: {e}"));
    }

    // espresence sensors
    let presence_trackers: HashMap<Id, stateful::Receiver<PresenceTrackerValue>> = config
        .presence_trackers
        .into_iter()
        .map(|tracker| {
            // println!("presence {} {}", tracker.config.id, tracker.topic);
            let subscription = state.subscriptions.subscribe_into_stateless(tracker.topic);
            let id = tracker.config.id.clone();
            let rx = presence_tracker::run(tracker.config, subscription);
            (id, rx)
        })
        .collect();

    for (tracker_id, tracker) in &presence_trackers {
        let tracker_id = tracker_id.clone();
        let mqtt = state.mqtt.clone();
        tracker.clone().for_each(move |(_, value)| {
            debug!("Presence tracker {tracker_id} value: {value:?}");
            mqtt.try_serialize_send(
                format!("robotica/state/{tracker_id}/presence"),
                &Json(value),
                Retain::Retain,
                QoS::AtLeastOnce,
            );
        });
    }

    // presence_trackers[0].clone().for_each(|(_, present)| {
    //     error!("Is Brian present? {present:#?}");
    // });

    // motion sensors, etc.
    let occupancy_sensors: HashMap<IdWithRoom, stateful::Receiver<OccupiedState>> = config
        .occupancy_sensors
        .into_iter()
        .map(|sensor| {
            let rx = occupancy::subscribe(&sensor.config, &mut state.subscriptions);
            (sensor.id, rx)
        })
        .collect();

    for (occupancy_id, occupancy) in &occupancy_sensors {
        let occupancy_id = occupancy_id.clone();
        let mqtt = state.mqtt.clone();
        occupancy.clone().for_each(move |(_, value)| {
            debug!("Occupancy sensor {occupancy_id} value: {value:?}");
            mqtt.try_serialize_send(
                occupancy_id.get_state_topic("occupancy"),
                &Json(value),
                Retain::Retain,
                QoS::AtLeastOnce,
            );
        });
    }

    // is_any_presence_in_room("brian", presence_trackers.clone()).for_each(|(_, present)| {
    //     error!("Is anyone present in brian? {present}");
    // });
    // auto_brightness_level().for_each(|(_, level)| {
    //     error!("Auto brightness level: {level}");
    // });
    // auto_temperature_level().for_each(|(_, level)| {
    //     error!("Auto temperature level: {level}");
    // });

    let message_sink = messages::create_message_sink(
        state.mqtt.clone(),
        config.message_routes,
        &presence_trackers,
    );

    {
        let message_sink = message_sink.clone();
        state
            .subscriptions
            .subscribe_into_stateless::<Json<Command>>("robotica/command/message")
            .for_each(move |command| {
                let message_sink = message_sink.clone();
                if let Json(Command::Message(message)) = command {
                    message_sink.try_send(message);
                } else {
                    error!("Received non-message command on robotica/command/message: {command:?}");
                }
            });
    }

    let (reminders, reminders_rx) = reminders::ReminderService::start(
        &config.reminders,
        postgres.clone(),
        message_sink.clone(),
    )
    .await;

    reminders_rx.send_to_mqtt_json(&state.mqtt, reminders_topic(), &SendOptions::new());

    {
        let reminders = reminders.clone();
        state
            .subscriptions
            .subscribe_into_stateless::<Json<ReminderCommand>>(reminder_command_topic())
            .for_each(move |Json(command)| {
                reminders.handle_command(command);
            });
    }

    if let Some(amber_config) = config.amber {
        let amber_account_id = Id::new("amber_account")
            .unwrap_or_else(|e| panic!("amber_account_id must be a valid Id: {e}"));

        let amber::Outputs {
            prices,
            tick,
            usage,
        } = amber::run(&amber_account_id, amber_config).unwrap_or_else(|e| {
            panic!("Error running amber: {e}");
        });
        amber::logging::log_prices(prices.clone(), tick.clone(), &config.influxdb);
        amber::logging::log_usage(usage, &config.influxdb);

        // Publish the current prices as a struct, so the frontend can
        // access each channel and know when the prices were last updated.
        prices.clone().send_to_mqtt_json(
            &state.mqtt,
            amber_account_id.get_state_topic("prices"),
            &SendOptions::new(),
        );

        // Publish the interval boundary tick so the frontend can
        // re-evaluate the current interval at each boundary, even when
        // the price data itself is unchanged.
        tick.clone().send_to_mqtt_json(
            &state.mqtt,
            amber_account_id.get_state_topic("tick"),
            &SendOptions::new(),
        );

        for water_heater in config.water_heaters {
            monitor_water_heater(
                &mut state,
                water_heater,
                &prices,
                &tick,
                message_sink.clone(),
            );
        }

        monitor_cars(
            &config.cars,
            &mut state,
            &postgres,
            &prices,
            &tick,
            &message_sink,
            &reminders,
        );
    } else {
        info!("No amber configuration found; skipping water heater and car monitoring");
    }

    for door_monitor_config in config.door_monitors {
        monitor_door(&mut state, door_monitor_config, message_sink.clone());
    }

    for owntracks_config in config.owntracks {
        monitor_owntracks(&mut state, owntracks_config, &postgres, &message_sink);
    }

    if let Some(open_epaper_link_config) = config.open_epaper_link {
        open_epaper_link::run(&open_epaper_link_config, &mut state.subscriptions);
    }

    if let Some(http_config) = config.http {
        // The web frontend is served the default profile, filtered per
        // user; it is also the basis of the per user websocket topic
        // permissions.
        let ui_default_config = config
            .ui
            .as_ref()
            .and_then(|ui| ui.profile_config("default").ok())
            .map(Arc::new);

        http::run(
            state.mqtt.clone(),
            http_config,
            ui_default_config,
            postgres.clone(),
        )
        .await
        .unwrap_or_else(|e| panic!("Error running http server: {e}"));
    }

    for hdmi_matrix_config in config.hdmi_matrices {
        hdmi_matrix::run(&mut state, &hdmi_matrix_config.id, &hdmi_matrix_config.addr);
    }

    let mut raw_metrics: Vec<metrics::RawMetric> = vec![];
    for metric in config.metrics {
        let raw: Vec<metrics::RawMetric> = metric.into();
        raw_metrics.extend(raw);
    }
    for metric in raw_metrics {
        metric.monitor(&mut state.subscriptions, &config.influxdb);
    }

    if let Some(executor_config) = config.executor {
        let calendar_message_config = config.calendar_message;
        executor(
            &mut state.subscriptions,
            state.mqtt.clone(),
            executor_config,
            Box::new(move |event, timezone| {
                calendar_to_sequence(event, timezone, calendar_message_config.as_ref())
            }),
            Local,
        )
        .unwrap_or_else(|err| {
            panic!("Failed to start executor: {err}");
        });
    }

    let night_mode_for_room: HashMap<String, stateful::Receiver<bool>> = config
        .night_mode
        .into_iter()
        .map(|mode| {
            let rx = fake_switch(
                &mut state,
                &mode.id.get_command_topic(""),
                &mode.id.get_state_topic("power"),
            );
            (mode.id.room, rx)
        })
        .collect();

    if let Some(lifx_config) = &config.lifx {
        let shared = SharedAutoLight {
            brightness: auto_brightness_level(),
            temperature: auto_temperature_level(),
            night_mode_for_room,
            presence_trackers,
            occupancy_sensors,
        };

        setup_lights(
            &mut state,
            lifx_config,
            &config.lights,
            &config.strips,
            &shared,
        )
        .await;
    } else {
        info!("No lifx configuration found; skipping light setup");
    }

    run_client(state.subscriptions, mqtt_rx, config.mqtt).unwrap_or_else(|e| {
        panic!("Error running mqtt client: {e}");
    });
}

fn monitor_door(
    state: &mut InitState,
    config: config::DoorMonitorConfig,
    message_sink: stateless::Sender<Message>,
) {
    let room_name = config.room_name;
    let vacant_message = format!("The {room_name} is vacant");
    let occupied_message = format!("The {room_name} is occupied");

    let light_topic = config.light_topic;
    let scene_name = SceneName::new(&config.scene_name);
    let audience = config.audience;

    let door: stateful::Receiver<DoorState> = state
        .subscriptions
        .subscribe_into_stateful::<Json<Door>>(&config.door_topic)
        .map(|(_, json)| json.into())
        .delay_input(
            &format!("{room_name} Rate Limited"),
            Duration::from_secs(config.rate_limit_secs),
            |_| true,
            DelayInputOptions::default(),
        );

    let mqtt = state.mqtt.clone();

    spawn(async move {
        let mut s = door.subscribe().await;

        while let Ok((old, door)) = s.recv_old_new().await {
            if old.is_some() {
                info!("{room_name} state: {door:?}");
                let action = match door {
                    DoorState::Open => LightCommand::TurnOff,
                    DoorState::Closed => LightCommand::TurnOn {
                        scene: scene_name.clone(),
                    },
                };
                let command = Command::Light(action);
                let message = match door {
                    DoorState::Open => &vacant_message,
                    DoorState::Closed => &occupied_message,
                };
                mqtt.try_serialize_send(
                    &light_topic,
                    &Json(command),
                    Retain::NoRetain,
                    QoS::ExactlyOnce,
                );
                message_sink.try_send(Message::new(
                    &room_name,
                    message,
                    MessagePriority::Info,
                    audience.clone(),
                ));
            }
        }
    });
}

#[allow(clippy::needless_pass_by_value)]
fn monitor_water_heater(
    state: &mut InitState,
    water_heater: config::WaterHeaterConfig,
    prices: &stateful::Receiver<std::sync::Arc<amber::Prices>>,
    tick: &stateless::Receiver<DateTime<Utc>>,
    message_sink: stateless::Sender<Message>,
) {
    let id = water_heater.id;

    let span = tracing::info_span!("Water Heater", id = %id);
    let _guard = span.enter();

    let is_on = state
        .subscriptions
        .subscribe_into_stateful::<Json<shelly::SwitchStatus>>(&water_heater.status_topic)
        .map(|(_, json)| json.0.output);

    let rules = state
        .subscriptions
        .subscribe_into_stateless::<Json<amber::rules::RuleSet<amber::water_heater::Request>>>(
            id.get_command_topic("amber_rules"),
        );

    let mqtt_clone = state.mqtt.clone();
    let water_heater_state = amber::water_heater::run(
        &id,
        &state.persistent_state_database,
        prices.clone(),
        tick.clone(),
        is_on,
        rules,
    );
    water_heater_state.clone().send_to_mqtt_json(
        &state.mqtt,
        id.get_state_topic("amber"),
        &SendOptions::new(),
    );
    let water_heater_request = water_heater_state
        .map(|(_, state)| *state.get_result())
        .rate_limit("amber/water_heater/ratelimit", Duration::from_mins(5));

    water_heater_request.for_each(move |(old, current)| {
        let command = match current {
            water_heater::Request::Heat => shelly::SwitchCommand::On(None),
            water_heater::Request::DoNotHeat => shelly::SwitchCommand::Off(None),
        };
        info!("Setting water heater to {:?}", command);
        let msg = MqttMessage::new(
            &water_heater.command_topic,
            command,
            Retain::NoRetain,
            QoS::ExactlyOnce,
        );
        mqtt_clone.try_send(msg);

        // Don't announce when first starting up.
        if old.is_some() {
            let message = match current {
                water_heater::Request::Heat => "Turning water heater on",
                water_heater::Request::DoNotHeat => "Turning water heater off",
            };
            message_sink.try_send(Message::new(
                "Water Heater",
                message,
                MessagePriority::Info,
                water_heater.audience.clone(),
            ));
        }
    });
}

fn monitor_cars(
    cars: &[car::Config],
    state: &mut InitState,
    postgres: &sqlx::Pool<sqlx::Postgres>,
    prices: &stateful::Receiver<std::sync::Arc<amber::Prices>>,
    tick: &stateless::Receiver<DateTime<Utc>>,
    message_sink: &stateless::Sender<Message>,
    reminders: &reminders::ReminderService,
) {
    let id = Id::new("tesla_account")
        .unwrap_or_else(|e| panic!("must be a valid tesla account id: {e}"));
    let token = tesla::token::run(&id, state).unwrap_or_else(|e| {
        panic!("Error running tesla token generator: {e}");
    });

    let teslas = cars.iter().filter_map(|car| match car.make {
        car::MakeConfig::Tesla(ref tesla) => Some((car, tesla)),
        car::MakeConfig::Unknown => None,
    });

    for (car, tesla) in teslas {
        monitor_tesla(
            car,
            tesla,
            state,
            postgres,
            prices,
            tick,
            &token,
            message_sink,
            reminders,
        );
    }
}

#[instrument(fields(id=%car.id), skip_all)]
#[allow(clippy::too_many_arguments)]
fn monitor_tesla(
    car: &car::Config,
    tesla: &tesla::Config,
    state: &mut InitState,
    postgres: &sqlx::Pool<sqlx::Postgres>,
    prices: &stateful::Receiver<std::sync::Arc<amber::Prices>>,
    tick: &stateless::Receiver<DateTime<Utc>>,
    token: &stateful::Receiver<std::sync::Arc<robotica_tokio::services::tesla::api::Token>>,
    message_sink: &stateless::Sender<Message>,
    reminders: &reminders::ReminderService,
) {
    let auto_charge = state
        .subscriptions
        .subscribe_into_stateless::<Json<Command>>(car.id.get_command_topic("auto_charge"));

    let min_charge_tomorrow = state
        .subscriptions
        .subscribe_into_stateless::<Parsed<u8>>(car.id.get_command_topic("min_charge_tomorrow"));

    let set_charge_end_time = state.subscriptions.subscribe_into_stateless::<Json<
        robotica_common::robotica::amber::car::SetChargeEndTime,
    >>(
        car.id.get_command_topic("set_charge_end_time")
    );

    let rules = state
        .subscriptions
        .subscribe_into_stateless::<Json<rules::RuleSet<ChargeRequest>>>(
            car.id.get_command_topic("amber_rules"),
        );

    let receivers = tesla::Receivers::new(tesla, state);

    let locations = tesla::monitor_teslamate_location::monitor(
        car,
        receivers.location.clone(),
        postgres.clone(),
    );

    locations.messages.send_to(message_sink);
    locations.location_message.send_to_mqtt_json(
        &state.mqtt,
        car.id.get_state_topic("locations"),
        &SendOptions::new(),
    );

    let charge_state = amber::car::run(
        car,
        &state.persistent_state_database,
        prices.clone(),
        tick.clone(),
        receivers.battery_level.clone(),
        min_charge_tomorrow,
        set_charge_end_time,
        receivers.is_charging.clone(),
        rules,
        Some(postgres.clone()),
    );
    charge_state.clone().send_to_mqtt_json(
        &state.mqtt,
        car.id.get_state_topic("amber"),
        &SendOptions::new(),
    );

    let charge_request = charge_state.clone().map(|(_, state)| *state.get_result());

    let expensive = tesla::monitor_location::expensive_price(
        prices.clone(),
        tick.clone(),
        tesla.expensive_price_threshold,
    );

    let monitor_charging_receivers = tesla::monitor_charging::Inputs::from_receivers(
        &receivers,
        charge_request,
        auto_charge,
        locations.is_home,
    );
    let outputs = tesla::monitor_charging::monitor_charging(
        &state.persistent_state_database,
        car,
        monitor_charging_receivers,
    )
    .unwrap_or_else(|e| {
        panic!("Error running tesla charging monitor: {e}");
    });

    outputs.auto_charge.send_to_mqtt_string(
        &state.mqtt,
        car.id.get_state_topic("auto_charge/power"),
        &SendOptions::new(),
    );

    let should_plugin_stream = tesla::monitor_location::monitor(
        car,
        message_sink.clone(),
        locations.location,
        charge_state,
        expensive,
        outputs.charging_information,
    );

    tesla::command_processor::run(car, tesla, outputs.commands, token.clone(), reminders)
        .send_to(message_sink);

    let monitor_doors_receivers = tesla::monitor_doors::MonitorInputs::from_receivers(&receivers);

    tesla::monitor_doors::monitor(
        car,
        monitor_doors_receivers,
        reminders,
        message_sink.clone(),
    );
    tesla::plug_in_reminder::plug_in_reminder(car, should_plugin_stream, reminders);
}

#[instrument(fields(id=%config.id), skip_all)]
fn monitor_owntracks(
    state: &mut InitState,
    config: config::OwnTracksSourceConfig,
    postgres: &sqlx::PgPool,
    message_sink: &stateless::Sender<Message>,
) {
    let location = state
        .subscriptions
        .subscribe_into_stateful::<Json<owntracks::LocationMessage>>(&config.topic);

    let locations = monitor_location::monitor(
        "OwnTracks",
        &config.name,
        monitor_location::AudienceConfig {
            locations: config.audience.locations,
            private: config.audience.private,
        },
        location,
        postgres.clone(),
        config.arrival_radius_m,
        config.exit_radius_m,
    );

    locations.messages.send_to(message_sink);
    locations.location_message.send_to_mqtt_json(
        &state.mqtt,
        config.id.get_state_topic("locations"),
        &SendOptions::new(),
    );
}

#[must_use]
fn fake_switch(
    state: &mut InitState,
    command_topic: &str,
    state_topic: &str,
) -> stateful::Receiver<bool> {
    let rx = state
        .subscriptions
        .subscribe_into_stateless::<Json<Command>>(command_topic);

    let rx = fake_switch::run(rx);
    rx.clone()
        .send_to_mqtt_string(&state.mqtt, state_topic, &SendOptions::new());
    rx.map(|(_, power)| power.is_on())
}

async fn setup_lights(
    state: &mut InitState,
    lifx: &config::LifxConfig,
    lights: &[config::LightConfig],
    strips: &[config::StripConfig],
    shared: &SharedAutoLight,
) {
    let lifx_config = DiscoverConfig {
        broadcast: lifx.broadcast.clone(),
        poll_time: std::time::Duration::from_secs(10),
        device_timeout: std::time::Duration::from_secs(45),
        api_timeout: std::time::Duration::from_secs(1),
        num_retries: 3,
    };
    let discover = lifx::discover(lifx_config)
        .await
        .unwrap_or_else(|e| panic!("Error discovering lifx devices: {e}"));

    let shared_scenes = lights::get_default_scenes();

    for light_config in lights {
        auto_light(state, &discover, &shared_scenes, shared, light_config);
    }

    for strip_config in strips {
        strip_light(state, &discover, &shared_scenes, shared, strip_config);
    }
}

struct SharedAutoLight {
    brightness: stateful::Receiver<f32>,
    temperature: stateful::Receiver<u16>,
    night_mode_for_room: HashMap<String, stateful::Receiver<bool>>,
    presence_trackers: HashMap<Id, stateful::Receiver<PresenceTrackerValue>>,
    occupancy_sensors: HashMap<IdWithRoom, stateful::Receiver<OccupiedState>>,
}

impl SharedAutoLight {
    fn get_auto_scene(&self, room: &str, fixed_brightness: Option<f32>) -> Scene {
        let brightness = fixed_brightness.map_or_else(
            || self.brightness.clone(),
            |level| {
                stateful::static_entity(
                    level,
                    format!("auto_brightness_for_room_{room}_fixed_{level}"),
                )
            },
        );

        let night_mode = self
            .night_mode_for_room
            .get(room)
            .cloned()
            .unwrap_or_else(|| {
                stateful::static_entity(false, format!("night_mode_for_room_{room}_default"))
            });

        let presence = is_any_presence_in_room(room, self.presence_trackers.clone());

        let default_id = IdWithRoom::new(room, "default")
            .unwrap_or_else(|e| panic!("occupancy_id must be a valid IdWithRoom: {e}"));
        let occupied = self
            .occupancy_sensors
            // TODO: only the "default" sensor is consumed here for now; the
            // OR-merge across all sensors in a room happens in a later refactor.
            .get(&default_id)
            .cloned()
            .unwrap_or_else(|| {
                stateful::static_entity(
                    OccupiedState::Vacant,
                    format!("occupied_for_room_{room}_default"),
                )
            });

        let rx = auto_light_color(
            brightness,
            self.temperature.clone(),
            night_mode,
            presence,
            occupied,
        );

        Scene::new(rx, SceneName::new("auto"))
    }
}

fn auto_light(
    init_state: &mut InitState,
    discover: &stateless::Receiver<lifx::Device>,
    shared_scenes: &SceneMap,
    shared: &SharedAutoLight,
    config: &config::LightConfig,
) {
    let inputs = lights::Inputs {
        commands: init_state
            .subscriptions
            .subscribe_into_stateless::<Json<Command>>(config.id.get_command_topic("")),
    };

    let hash_map: HashMap<SceneName, Scene> = config
        .scenes
        .iter()
        .map(|(name, scene_config)| {
            let scene = scene_config.get_scene(init_state, name.clone());
            (name.clone(), scene)
        })
        .collect();

    let auto_scene = shared.get_auto_scene(&config.id.room, config.fixed_brightness);

    let scene_map = {
        let mut scene_map = SceneMap::new(HashMap::new());
        scene_map.merge(shared_scenes.clone());
        scene_map.merge(SceneMap::new(hash_map));
        scene_map.insert(SceneName::new("auto"), auto_scene);
        scene_map
    };

    let lights::Outputs { pc, scene } = run_auto_light(
        inputs,
        &init_state.persistent_state_database,
        scene_map,
        config.flash_color.clone(),
        &config.id,
    );

    scene.send_to_mqtt_string(
        &init_state.mqtt,
        config.id.get_state_topic("scene"),
        &SendOptions::new(),
    );

    send_to_device(&config.id, &config.device, pc, discover, init_state, false);
}

fn split_light(
    init_state: &mut InitState,
    shared_scenes: &SceneMap,
    shared: &SharedAutoLight,
    priority: usize,
    strip_config: &config::StripConfig,
    split_config: &config::SplitLightConfig,
) -> stateful::Receiver<SplitPowerColor> {
    let id = &split_config.id;
    let scenes = &split_config.scenes;
    let flash_color = &split_config.flash_color;

    let inputs = lights::Inputs {
        commands: init_state
            .subscriptions
            .subscribe_into_stateless::<Json<Command>>(id.get_command_topic("")),
    };

    let hash_map: HashMap<SceneName, Scene> = scenes
        .iter()
        .map(|(name, scene_config)| {
            let scene = scene_config.get_scene(init_state, name.clone());
            (name.clone(), scene)
        })
        .collect();

    let auto_scene = shared.get_auto_scene(&id.room, strip_config.fixed_brightness);

    let scene_map = {
        let mut scene_map = SceneMap::new(HashMap::new());
        scene_map.merge(shared_scenes.clone());
        scene_map.merge(SceneMap::new(hash_map));
        scene_map.insert(SceneName::new("auto"), auto_scene);
        scene_map
    };

    let lights::SplitOutputs { spc, scene } = run_split_light(
        inputs,
        &init_state.persistent_state_database,
        scene_map,
        flash_color.clone(),
        id,
        priority,
    );

    scene.send_to_mqtt_string(
        &init_state.mqtt,
        id.get_state_topic("scene"),
        &SendOptions::new(),
    );

    spc
}

fn strip_light(
    init_state: &mut InitState,
    discover: &stateless::Receiver<lifx::Device>,
    shared_scenes: &SceneMap,
    shared: &SharedAutoLight,
    config: &config::StripConfig,
) {
    let span = span!(tracing::Level::INFO, "strip_light", id = %config.id);
    let _guard = span.enter();

    let (combined_tx, combined_rx) = stateful::create_pipe("combined");

    for (priority, split) in config.splits.iter().enumerate() {
        split_light(init_state, shared_scenes, shared, priority, config, split)
            .send_to(&combined_tx);
    }

    let splits: Vec<_> = config
        .splits
        .iter()
        .map(|split| lights::SplitLightConfig {
            begin: split.begin,
            number: split.number,
        })
        .collect();

    let merge_config = lights::MergeLightConfig {
        splits,
        number_of_lights: config.number_of_lights,
    };

    let pc = lights::run_merge_light(combined_rx, &config.id, merge_config);

    send_to_device(&config.id, &config.device, pc, discover, init_state, true);
}

#[instrument(skip_all)]
fn send_to_device(
    id: &IdWithRoom,
    device: &config::LightDeviceConfig,
    pc: stateful::Receiver<PowerColor>,
    discover: &stateless::Receiver<lifx::Device>,
    init_state: &InitState,
    multiple_zones: bool,
) {
    let id_clone = id.clone();
    let output = match device {
        config::LightDeviceConfig::Lifx { lifx_id } => lifx::device_entity(
            pc,
            *lifx_id,
            discover,
            DeviceConfig::default().set_multiple_zones(multiple_zones),
        ),
        config::LightDeviceConfig::Debug { lifx_id } => {
            let lifx_id = *lifx_id;
            pc.map(move |(_, pc)| {
                info!(%id_clone, "Debug {lifx_id}: {pc:?}");
                State::Online(pc)
            })
        }
    };

    output.clone().send_to_mqtt_json(
        &init_state.mqtt,
        id.get_state_topic("status"),
        &SendOptions::new(),
    );

    output
        .map(|(_, pc)| match pc {
            State::Online(PowerColor::On(..)) => PowerState::On,
            State::Online(PowerColor::Off) => PowerState::Off,
            State::Offline => PowerState::Offline,
        })
        .send_to_mqtt_json(
            &init_state.mqtt,
            id.get_state_topic("power"),
            &SendOptions::new(),
        );
}
