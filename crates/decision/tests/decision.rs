#[cfg(test)]
mod tests {
    use std::{
        io::{Read, Write},
        net::TcpListener,
        thread,
        time::{Duration, Instant},
    };
    use symphony_decision::*;

    fn request() -> Request {
        Request {
            state: "estado".into(),
            questions: vec![Question::Noul {
                prompt: "¿actuar?".into(),
            }],
        }
    }
    fn answer(p: f64) -> Vec<Decision> {
        vec![Decision::Noul {
            value: true,
            probabilities: vec![1.0 - p, p],
        }]
    }

    #[test]
    fn bordes_y_fallback() {
        for (p, expected) in [
            (0.59, Cascade::Escalate),
            (0.6, Cascade::Confirm),
            (0.9, Cascade::Confirm),
            (0.91, Cascade::Act),
        ] {
            let result = ValidatedDecisions::new(&request(), answer(p));
            assert_eq!(cascade(Some(&result)), expected);
        }
        assert_eq!(cascade(None), Cascade::Escalate);
        assert_eq!(
            cascade(Some(&Err(Error::Invalid("fallo".into())))),
            Cascade::Escalate
        );
    }

    #[test]
    fn confianza_elegida_y_minimo_del_lote() {
        let mut r = request();
        r.questions.push(r.questions[0].clone());
        let mut decisions = answer(0.99);
        decisions.extend(answer(0.1));
        let validated = ValidatedDecisions::new(&r, decisions).unwrap();
        assert_eq!(validated.confidence(), 0.1);
        assert_eq!(validated.decisions().len(), 2);
        assert_eq!(cascade(Some(&Ok(validated))), Cascade::Escalate);
    }

    #[test]
    fn timeout_no_se_renueva_con_cada_byte() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let server = thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            for byte in response("[]") {
                if socket.write_all(&[byte]).is_err() {
                    break;
                }
                thread::sleep(Duration::from_millis(40));
            }
        });
        let client = HttpDecisionModel::new(&url, Duration::from_millis(200)).unwrap();
        let start = Instant::now();
        assert_eq!(cascade(Some(&client.decide(&request()))), Cascade::Escalate);
        assert!(start.elapsed() < Duration::from_secs(1));
        server.join().unwrap();
    }

    #[test]
    fn rangos_y_distribuciones() {
        for n in [0, 1, 255, 256] {
            let q = Question::Choice {
                prompt: "x".into(),
                options: vec!["x".into(); n],
            };
            assert_eq!(q.validate().is_ok(), (1..=255).contains(&n));
        }
        for levels in [0, 1, 2, 10, 11] {
            assert_eq!(
                Question::Score {
                    prompt: "x".into(),
                    levels
                }
                .validate()
                .is_ok(),
                (2..=10).contains(&levels)
            );
        }
        for p in [f64::NAN, f64::INFINITY, -0.1, 1.1] {
            assert!(ValidatedDecisions::new(&request(), answer(p)).is_err());
        }
        for probabilities in [vec![0.2, 0.2], vec![1.0], vec![0.0, 0.0, 1.0]] {
            assert!(
                ValidatedDecisions::new(
                    &request(),
                    vec![Decision::Noul {
                        value: false,
                        probabilities
                    }]
                )
                .is_err()
            );
        }
        assert!(ValidatedDecisions::new(&request(), vec![]).is_err());
        assert!(
            ValidatedDecisions::new(
                &request(),
                vec![Decision::Choice {
                    index: 0,
                    probabilities: vec![1.0]
                }]
            )
            .is_err()
        );
        let r = Request {
            state: "".into(),
            questions: vec![Question::Score {
                prompt: "".into(),
                levels: 2,
            }],
        };
        assert!(
            ValidatedDecisions::new(
                &r,
                vec![Decision::Score {
                    level: 2,
                    probabilities: vec![0.0, 1.0]
                }]
            )
            .is_err()
        );
        assert!(
            ValidatedDecisions::new(
                &r,
                vec![Decision::Score {
                    level: 1,
                    probabilities: vec![0.0, 1.0]
                }]
            )
            .is_ok()
        );
        let r = Request {
            state: "".into(),
            questions: vec![Question::Choice {
                prompt: "".into(),
                options: vec!["x".into()],
            }],
        };
        assert!(
            ValidatedDecisions::new(
                &r,
                vec![Decision::Choice {
                    index: 0,
                    probabilities: vec![1.0]
                }]
            )
            .is_ok()
        );
    }

    fn serve(response: Vec<u8>, delay: Duration) -> (HttpDecisionModel, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/decision", listener.local_addr().unwrap());
        let server = thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut bytes = Vec::new();
            let mut b = [0];
            while !bytes.ends_with(b"\r\n\r\n") {
                socket.read_exact(&mut b).unwrap();
                bytes.push(b[0]);
            }
            let header = String::from_utf8(bytes).unwrap();
            assert!(header.starts_with("POST /decision HTTP/1.1"));
            let length: usize = header
                .lines()
                .find_map(|l| l.strip_prefix("Content-Length: "))
                .unwrap()
                .trim()
                .parse()
                .unwrap();
            let mut body = vec![0; length];
            socket.read_exact(&mut body).unwrap();
            assert!(serde_json::from_slice::<Request>(&body).is_ok());
            thread::sleep(delay);
            let _ = socket.write_all(&response);
        });
        (
            HttpDecisionModel::new(&url, Duration::from_millis(100)).unwrap(),
            server,
        )
    }
    fn response(body: &str) -> Vec<u8> {
        format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .into_bytes()
    }

    #[test]
    fn http_valida_y_fallback_errores() {
        let good = serde_json::to_string(&answer(0.95)).unwrap();
        for (wire, expected) in [
            (response(&good), Cascade::Act),
            (response("[]"), Cascade::Escalate),
            (response("no JSON"), Cascade::Escalate),
            (
                b"HTTP/1.1 302 Found\r\nContent-Length: 0\r\n\r\n".to_vec(),
                Cascade::Escalate,
            ),
            (
                b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nx".to_vec(),
                Cascade::Escalate,
            ),
            (
                b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n".to_vec(),
                Cascade::Escalate,
            ),
        ] {
            let (client, server) = serve(wire, Duration::ZERO);
            assert_eq!(cascade(Some(&client.decide(&request()))), expected);
            server.join().unwrap();
        }
    }

    #[test]
    fn timeout_total_y_backend_ausente() {
        let (client, server) = serve(response("[]"), Duration::from_millis(300));
        let start = Instant::now();
        assert_eq!(cascade(Some(&client.decide(&request()))), Cascade::Escalate);
        assert!(start.elapsed() < Duration::from_millis(280));
        server.join().unwrap();
        assert!(
            HttpDecisionModel::from_config(&symphony_core::DecisionConfig::default())
                .unwrap()
                .is_none()
        );
        for url in [
            "http://example.com/",
            "http://localhost/",
            "http://10.0.0.1/",
            "http://127.0.0.1@10.0.0.1/",
        ] {
            assert!(HttpDecisionModel::new(url, Duration::from_secs(1)).is_err());
        }
    }
}
