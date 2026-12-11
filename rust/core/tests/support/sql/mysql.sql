DELIMITER //
CREATE DATABASE app//
CREATE DATABASE hidden//
CREATE DATABASE `Dot.Schema`//
CREATE DATABASE secret//
CREATE TABLE hidden.target(id INT PRIMARY KEY)//
INSERT INTO hidden.target VALUES (1)//
CREATE TABLE app.items(
 id INT AUTO_INCREMENT PRIMARY KEY,
 target INT,
 name VARCHAR(32) NOT NULL DEFAULT 'it''s',
 amount DECIMAL(10,2) DEFAULT 0,
 doubled DECIMAL(12,2) GENERATED ALWAYS AS (amount * 2) VIRTUAL,
 updated TIMESTAMP(3) NULL DEFAULT CURRENT_TIMESTAMP(3) ON UPDATE CURRENT_TIMESTAMP(3) INVISIBLE,
 UNIQUE KEY items_name (name),
 KEY items_prefix (name(4)),
 CONSTRAINT items_target FOREIGN KEY (target) REFERENCES hidden.target(id) ON DELETE CASCADE,
 CONSTRAINT items_amount CHECK (amount >= 0)) ENGINE=InnoDB//
INSERT INTO app.items(target, name, amount) VALUES (1,'one',1.50),(NULL,'two',2),(NULL,'three',3),(NULL,'four',4),(NULL,'five',5),(NULL,'six',6),(NULL,'seven',7),(NULL,'eight',8),(NULL,'nine',9),(NULL,'ten',10)//
CREATE VIEW app.v AS SELECT id, name FROM app.items//
CREATE TABLE app.counter_log(n INT)//
INSERT INTO app.counter_log VALUES (0)//
CREATE FUNCTION app.double_it(x INT) RETURNS INT DETERMINISTIC NO SQL RETURN x * 2//
CREATE PROCEDURE app.report(IN lim INT, OUT total INT) READS SQL DATA SELECT COUNT(*) INTO total FROM app.items//
CREATE FUNCTION app.bump() RETURNS INT DETERMINISTIC MODIFIES SQL DATA BEGIN UPDATE app.counter_log SET n = n + 1; RETURN 1; END//
CREATE TABLE `Dot.Schema`.`a.b`(id INT)//
CREATE TABLE secret.hidden_rows(id INT)//
CREATE ROLE writer, viewer, bridge//
GRANT INSERT ON app.* TO writer//
GRANT SELECT ON hidden.* TO viewer//
GRANT SELECT, SHOW VIEW, EXECUTE ON app.* TO 'reader'@'%'//
GRANT SELECT ON hidden.* TO 'reader'@'%'//
GRANT SELECT ON `Dot.Schema`.* TO 'reader'@'%'//
DELIMITER ;
