// Снимок подписей отчёта из src/i18n/{en,sr}.js. Остальные строки интерфейса серверу не нужны.
pub(in crate::heavy::report) fn tr<'a>(lang: &str, key: &'a str) -> &'a str {
    let (en, sr) = match key {
        "{0} мин" => ("{0} min", "{0} min"),
        "{0} ч" => ("{0} h", "{0} h"),
        "{0} дн" => ("{0} d", "{0} d"),
        "Первых касаний" => ("First touches", "Prvi kontakti"),
        "сколько контактов получили первое сообщение за период" => {
            (
                "how many contacts got their first message in the period",
                "koliko kontakata je dobilo prvu poruku u periodu",
            )
        }
        "Ответили" => ("Replied", "Odgovorili"),
        "{0}% сделок, по которым работали за период" => (
            "{0}% of the deals worked on in the period",
            "{0}% poslova na kojima se radilo u periodu",
        ),
        "{0}% контактов, кому написали" => (
            "{0}% of the contacts written to",
            "{0}% kontakata kojima je pisano",
        ),
        "Встречи и КП" => ("Meetings and proposals", "Sastanci i ponude"),
        "сделок дошли до встречи или КП за период" => (
            "deals reached a meeting or proposal in the period",
            "poslova je stiglo do sastanka ili ponude u periodu",
        ),
        "сколько контактов добавили в базу за период" => (
            "how many contacts were added to the base in the period",
            "koliko kontakata je dodato u bazu u periodu",
        ),
        "Сколько новых обращений пришло за период" => (
            "How many new requests came in during the period",
            "Koliko novih upita je stiglo u periodu",
        ),
        "столько же, сколько в прошлом таком же периоде ({0})" => {
            (
                "the same as in the same previous period ({0})",
                "isto kao u istom prethodnom periodu ({0})",
            )
        }
        "{0}{1}% к прошлому такому же периоду (было {2})" => (
            "{0}{1}% vs. the same previous period (was {2})",
            "{0}{1}% u odnosu na isti prethodni period (bilo je {2})",
        ),
        "Загружено в базу" => ("Added to the base", "Dodato u bazu"),
        "Новые лиды" => ("New leads", "Novi lidovi"),
        "Первое касание базы" => ("First touch of the base", "Prvi kontakt baze"),
        "сколько контакт ждёт первого сообщения после загрузки в базу, у половины быстрее" => {
            (
                "how long a contact waits for the first message after being loaded into the base, half faster",
                "koliko kontakt čeka prvu poruku posle učitavanja u bazu, polovina brže",
            )
        }
        "Отвечаем на новый лид" => {
            ("Reply to a new lead", "Odgovaramo na novi lid")
        }
        "в рабочее время, у половины лидов быстрее · ночью и в выходные: {0}" => {
            (
                "during working hours, half of the leads faster · at night and on weekends: {0}",
                "u radno vreme, polovina lidova brže · noću i vikendom: {0}",
            )
        }
        "Успешные сделки" => ("Won deals", "Uspešni poslovi"),
        "закрыты успешно за период · в прошлом таком же периоде {0}" => {
            (
                "closed as won during the period · in the same previous period {0}",
                "uspešno zatvoreni u periodu · u istom prethodnom periodu {0}",
            )
        }
        "Брошенные лиды" => ("Abandoned leads", "Napušteni lidovi"),
        "{0}% открытых: больше {1} дней без движения и без задачи" => {
            (
                "{0}% of open: without movement and without a task for more than {1} days",
                "{0}% otvorenih: više od {1} dana bez pomaka i bez zadatka",
            )
        }
        "Средний чек" => ("Average check", "Prosečan iznos"),
        "по {0} успешным сделкам, всего {1}" => (
            "across {0} won deals, total {1}",
            "po {0} uspešnih poslova, ukupno {1}",
        ),
        "нет данных" => ("no data", "nema podataka"),
        "У успешных сделок не заполнен бюджет" => (
            "Won deals have no budget filled in",
            "Uspešni poslovi nemaju popunjen budžet",
        ),
        "Успешных сделок за период нет" => (
            "No won deals in the period",
            "Nema uspešnih poslova u periodu",
        ),
        "Сделка длится" => ("Deal duration", "Trajanje posla"),
        "от первого обращения до оплаты, у половины сделок быстрее" => {
            (
                "from the first request to payment, half of the deals faster",
                "od prvog upita do plaćanja, polovina poslova brže",
            )
        }
        "Успешных сделок {0} против {1} в прошлом периоде. Что пошло не так?" => {
            (
                "{0} won deals vs. {1} in the previous period. What went wrong?",
                "Uspešnih poslova {0} naspram {1} u prethodnom periodu. Šta je pošlo naopako?",
            )
        }
        "лид|лида|лидов" => ("lead|leads", "lid|lida|lidova"),
        "{0} {1} ({2}% открытых) больше {3} дней без движения и без задачи. Кто и когда их разберёт?" => {
            (
                "{0} {1} ({2}% of open) without movement and without a task for more than {3} days. Who will sort them out and when?",
                "{0} {1} ({2}% otvorenih) više od {3} dana bez pomaka i bez zadatka. Ko će ih i kada srediti?",
            )
        }
        "Половина новых лидов в рабочее время ждёт ответа дольше {0}. Что мешает отвечать за 15 минут?" => {
            (
                "Half of new leads during working hours wait longer than {0} for a reply. What prevents replying within 15 minutes?",
                "Polovina novih lidova u radno vreme čeka odgovor duže od {0}. Šta nas sprečava da odgovorimo za 15 minuta?",
            )
        }
        "Лиды ночью и в выходные ждут ответа {0}. Нужно ли дежурство или автоответ?" => {
            (
                "Leads at night and on weekends wait {0} for a reply. Do we need someone on duty or an auto-reply?",
                "Lidovi noću i vikendom čekaju odgovor {0}. Da li je potrebno dežurstvo ili automatski odgovor?",
            )
        }
        "Контакты из базы ждут первого сообщения {0}. Хватает ли рук на базу?" => {
            (
                "Contacts from the base wait {0} for the first message. Do we have enough hands for the base?",
                "Kontakti iz baze čekaju prvu poruku {0}. Da li imamo dovoljno ljudi za bazu?",
            )
        }
        "{0} {1} из базы ещё не получили первого сообщения. Когда до них дойдём?" => {
            (
                "{0} {1} from the base have not received the first message yet. When will we get to them?",
                "{0} {1} iz baze još nije dobilo prvu poruku. Kada ćemo stići do njih?",
            )
        }
        "контакт|контакта|контактов" => {
            ("contact|contacts", "kontakt|kontakta|kontakata")
        }
        "{0} {1} так и не получили первого касания. Почему?" => (
            "{0} {1} never got a first touch. Why?",
            "{0} {1} nikada nije dobilo prvi kontakt. Zašto?",
        ),
        "Лидов стало меньше на {0}% к прошлому периоду. Что изменилось в источниках?" => {
            (
                "{0}% fewer leads than in the previous period. What changed in the sources?",
                "Lidova je manje za {0}% u odnosu na prethodni period. Šta se promenilo u izvorima?",
            )
        }
        "Пинговали только {0}% сделок, по которым работали за период. Почему не пингуем?" => {
            (
                "Only {0}% of the deals worked on during the period were pinged. Why aren't we pinging?",
                "Pingovano je samo {0}% poslova na kojima se radilo u periodu. Zašto ne pingujemo?",
            )
        }
        "Только {0}% молчащих лидов получили повторное сообщение от менеджера. Почему не пингуем?" => {
            (
                "Only {0}% of silent leads got a follow-up message from a manager. Why aren't we pinging?",
                "Samo {0}% lidova koji ćute dobilo je ponovnu poruku od menadžera. Zašto ne pingujemo?",
            )
        }
        "У {0} успешно {1}% закрытых за период сделок, у {2} — {3}%. В чём разница в работе?" => {
            (
                "{0} won {1}% of deals closed during the period, {2} — {3}%. What is the difference in their work?",
                "{0} je uspešno zatvorio {1}% poslova zatvorenih u periodu, {2} — {3}%. U čemu je razlika u radu?",
            )
        }
        "{0} доводит до сделки {1}% лидов, {2} — {3}%. В чём разница в работе?" => {
            (
                "{0} turns {1}% of leads into deals, {2} — {3}%. What is the difference in their work?",
                "{0} pretvara u posao {1}% lidova, {2} — {3}%. U čemu je razlika u radu?",
            )
        }
        "У успешных сделок не заполнен бюджет. Когда команда начнёт его вносить?" => {
            (
                "Won deals have no budget filled in. When will the team start entering it?",
                "Uspešni poslovi nemaju popunjen budžet. Kada će tim početi da ga unosi?",
            )
        }
        "просроченные задачи" => ("overdue tasks", "zakasneli zadaci"),
        "без задачи после касания" => {
            ("no task after a touch", "bez zadatka posle kontakta")
        }
        "брошенные" => ("abandoned", "napušteni"),
        "открытые сделки" => ("open deals", "otvoreni poslovi"),
        "новые лиды периода" => ("new leads of the period", "novi lidovi perioda"),
        "сделки в работе за период" => {
            ("deals worked on in the period", "poslovi u radu u periodu")
        }
        "первое касание за период" => {
            ("first touch in the period", "prvi kontakt u periodu")
        }
        "дошли до встречи или КП за период" => (
            "reached a meeting or proposal in the period",
            "stigli do sastanka ili ponude u periodu",
        ),
        "откликнулись за период" => {
            ("replied in the period", "odgovorili u periodu")
        }
        "ответили" => ("replied", "odgovorili"),
        "пинговали за период" => ("pinged in the period", "pingovani u periodu"),
        "пинговали" => ("pinged", "pingovani"),
        "закрыты за период" => ("closed in the period", "zatvoreni u periodu"),
        "успешные из лидов периода" => {
            ("won from the period’s leads", "uspešni od lidova perioda")
        }
        "закрытые из лидов периода" => (
            "lost from the period’s leads",
            "zatvoreni od lidova perioda",
        ),
        "в работе из лидов периода" => (
            "in progress from the period’s leads",
            "u radu od lidova perioda",
        ),
        "успешные за период" => ("won in the period", "uspešni u periodu"),
        "брошенные сейчас" => ("abandoned now", "napušteni sada"),
        "в работе на этапе КП и дальше" => (
            "open at proposal stage or later",
            "u radu u fazi ponude i dalje",
        ),
        "Все менеджеры" => ("All managers", "Svi menadžeri"),
        "успешные за период с бюджетом" => (
            "won in the period with a budget",
            "uspešni u periodu sa budžetom",
        ),
        "сейчас на этапе" => ("on the stage now", "trenutno u fazi"),
        "пришли на этап за период" => {
            ("reached the stage in the period", "stigli u fazu u periodu")
        }
        "дошли до этапа" => ("reached the stage", "stigli do faze"),
        "сейчас на этапе, дольше всех сверху" => (
            "on the stage now, longest first",
            "trenutno u fazi, najduži na vrhu",
        ),
        "ушли с этапа за период" => {
            ("left the stage in the period", "napustili fazu u periodu")
        }
        "без источника" => ("no source", "bez izvora"),
        "успешные" => ("won", "uspešni"),
        "неделя с {date}" => ("week of {date}", "nedelja od {date}"),
        "первое касание" => ("first touch", "prvi kontakt"),
        "дошли до КП" => ("reached a proposal", "stigli do ponude"),
        "дошли до встречи" => ("reached a meeting", "stigli do sastanka"),
        "Неизвестная цифра отчёта" => {
            ("Unknown report figure", "Nepoznat broj izveštaja")
        }
        "Пингов" => ("Pings", "Pingovi"),
        "Звонков и сообщений" => ("Calls and messages", "Pozivi i poruke"),
        "Задач выполнено" => ("Tasks completed", "Završeni zadaci"),
        "Переводов по этапам" => ("Stage moves", "Prelasci između faza"),
        "Лид ответил" => ("Lead replied", "Lid je odgovorio"),
        "Дошли до КП" => ("Reached proposal", "Stigli do ponude"),
        "Дошли до встречи" => ("Reached meeting", "Stigli do sastanka"),
        "Успешных сделок" => ("Won deals", "Uspešnih poslova"),
        "Выручка" => ("Revenue", "Prihod"),
        "Касание → ответ" => ("Touch → reply", "Kontakt → odgovor"),
        "Касание → КП" => ("Touch → proposal", "Kontakt → ponuda"),
        "Касание → встреча" => ("Touch → meeting", "Kontakt → sastanak"),
        "Касание → успех" => ("Touch → won", "Kontakt → uspeh"),
        "Скорость первого касания" => {
            ("First touch speed", "Brzina prvog kontakta")
        }
        "Задачи вовремя" => ("Tasks on time", "Zadaci na vreme"),
        "Просрочено задач сейчас" => {
            ("Overdue tasks now", "Zadaci koji sada kasne")
        }
        "Без задачи после касания" => {
            ("No task after touch", "Bez zadatka posle kontakta")
        }
        "Брошено" => ("Abandoned", "Napušteno"),
        "Сделок в работе" => ("Deals in progress", "Poslova u radu"),
        "сделки с просроченными задачами" => {
            ("deals with overdue tasks", "poslovi sa zakasnelim zadacima")
        }
        "сделки с задачами на сегодня" => {
            ("deals with tasks for today", "poslovi sa zadacima za danas")
        }
        "открытые сделки без задач" => {
            ("open deals with no tasks", "otvoreni poslovi bez zadataka")
        }
        "сделки, где за сутки что-то изменилось" => (
            "deals that changed in the last 24 hours",
            "poslovi koji su se promenili u poslednja 24 sata",
        ),
        _ => return key,
    };
    match lang {
        "en" => en,
        "sr" => sr,
        _ => key,
    }
}
