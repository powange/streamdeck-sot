import streamDeck from "@elgato/streamdeck";

import { BalanceProgress } from "./actions/balance";
import { CommendationProgress } from "./actions/commendation";
import { CookingTimer } from "./actions/cooking-timer";
import { EclipseSchedule } from "./actions/eclipse";
import { SeasonProgressAction } from "./actions/season";
import { FactionLevelProgress } from "./actions/faction-level";
import { GameClock } from "./actions/game-clock";
import { GameTimer } from "./actions/game-timer";
import { ServerAction } from "./actions/server";
import { SessionCounter } from "./actions/session-counter";
import { StormTracker } from "./actions/storm";
import { Stopwatch } from "./actions/stopwatch";
import { XboxAchievementProgress } from "./actions/xbox-achievement";
import { watchGameSessions } from "./game-session";

streamDeck.logger.setLevel("info");

streamDeck.actions.registerAction(new CookingTimer());
streamDeck.actions.registerAction(new GameTimer());
streamDeck.actions.registerAction(new Stopwatch());
streamDeck.actions.registerAction(new SessionCounter());
streamDeck.actions.registerAction(new CommendationProgress());
streamDeck.actions.registerAction(new FactionLevelProgress());
streamDeck.actions.registerAction(new BalanceProgress());
streamDeck.actions.registerAction(new SeasonProgressAction());
streamDeck.actions.registerAction(new StormTracker());
streamDeck.actions.registerAction(new GameClock());
streamDeck.actions.registerAction(new EclipseSchedule());
streamDeck.actions.registerAction(new XboxAchievementProgress());
streamDeck.actions.registerAction(new ServerAction());

watchGameSessions();

streamDeck.connect();
