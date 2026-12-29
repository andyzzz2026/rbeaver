image1.png
Mô tả hành vi có thể chọn 1 hay nhiều row trên table và right click, sẽ hiển thị ra menu tuy nhiên chỉ cần implement các tính năng sau đây:

- Export data, hỗ trợ CSV, JSON, SQL, XML: image2.png

- General SQL: image3.png
Ví dụ khi tôi chọn INSERT sẽ hiển thị ra popup và có thể copy value sau:

INSERT INTO booking.booking_reference
(id, code, channel_code, booking_id, service_code, from_date, `to_date`, slot_id, job_field_id, job_occupation_id, displayed_area, created_at, created_by, updated_at, updated_by, created_source, update_ts)
VALUES(7, 'ref-B20b146597', 'vl24h', 185, NULL, '2020-05-20', '2020-06-16', 11401, 113, NULL, 2, '2020-05-20 15:48:35.000', 'phonggp@timviecnhanh.com', '2020-05-20 15:48:35.000', 'phonggp@timviecnhanh.com', 'crm', '2021-02-25 21:53:15.000');
INSERT INTO booking.booking_reference
(id, code, channel_code, booking_id, service_code, from_date, `to_date`, slot_id, job_field_id, job_occupation_id, displayed_area, created_at, created_by, updated_at, updated_by, created_source, update_ts)
VALUES(8, 'ref-B20b249679', 'vl24h', 185, NULL, '2020-05-20', '2020-06-16', 11402, 113, NULL, 2, '2020-05-20 15:48:35.000', 'phonggp@timviecnhanh.com', '2020-05-20 15:48:35.000', 'phonggp@timviecnhanh.com', 'crm', '2021-02-25 21:53:15.000');
INSERT INTO booking.booking_reference
(id, code, channel_code, booking_id, service_code, from_date, `to_date`, slot_id, job_field_id, job_occupation_id, displayed_area, created_at, created_by, updated_at, updated_by, created_source, update_ts)
VALUES(25, 'ref-B08bn280947', 'tvn', 192, NULL, '2020-05-22', '2020-08-30', 4201, 0, NULL, 2, '2020-05-22 21:59:15.000', 'phonggp@timviecnhanh.com', '2020-05-22 21:59:15.000', 'phonggp@timviecnhanh.com', 'crm', '2021-02-25 21:53:15.000');

